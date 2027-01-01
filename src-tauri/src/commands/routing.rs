/// IPC 命令 — App-Matrix 应用分流路由
/// 作者: TanXiang
use crate::error::{ApiResponse, AppError};
use crate::system::process::{
    get_active_processes, get_installed_apps, pick_local_application, InstalledAppInfo,
    SystemProcess,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use tauri::AppHandle;
use tracing::info;

/// 合法的自定义规则类型白名单（与 config_builder 生成路由规则时支持的类型一致）
const VALID_RULE_TYPES: [&str; 6] = [
    "domain",
    "domain_suffix",
    "domain_keyword",
    "domain_regex",
    "ip_cidr",
    "rule_set",
];

/// 从指定配置提取真实存在的 outbound tag，供保存校验与配置重建共用。
/// 不预置 direct/block/proxy：调用方必须以当前配置实际声明为准。
pub fn outbound_tags_from_config(config: &serde_json::Value) -> std::collections::HashSet<String> {
    config
        .get("outbounds")
        .and_then(|outbounds| outbounds.as_array())
        .map(|outbounds| {
            outbounds
                .iter()
                .filter_map(|outbound| outbound.get("tag").and_then(|tag| tag.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 读取 config.json 提取所有出站 tag 集合，用于校验 outbound_tag 合法性
///
/// 校验策略：
/// 1. 基础出站 "direct" / "block" / "proxy" 始终合法
/// 2. 读取 config.json 的 outbounds[].tag 补充当前节点/策略组 tag
/// 3. config.json 缺失或解析失败时退化为仅基础白名单（宽松降级，不阻断操作）
fn known_outbound_tags() -> std::collections::HashSet<String> {
    let mut tags: std::collections::HashSet<String> = ["direct", "block", "proxy"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let config_path = crate::get_config_dir().join("config.json");
    if let Ok(content) = fs::read_to_string(&config_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
            tags.extend(outbound_tags_from_config(&val));
        }
    }
    tags
}

/// 校验 outbound_tag 在已知出站集合内，防止写入 sing-box 无法解析的规则导致内核启动失败
fn validate_outbound_tag(tag: &str) -> Result<(), AppError> {
    let trimmed = tag.trim();
    if trimmed.is_empty() || trimmed == "default" {
        // 空值/default 由调用方按"清除规则"语义处理
        return Ok(());
    }
    if known_outbound_tags().contains(trimmed) {
        Ok(())
    } else {
        Err(AppError::Validation(format!(
            "未知的出站标识: {}（必须为 direct/block/proxy 或当前配置中的节点名称）",
            trimmed
        )))
    }
}

/// 解析单条自定义规则中的多个匹配项（支持换行、中英文逗号、分号、空格分隔及 # 行内注释）
///
/// `domain_regex` 仅按换行拆分，避免误拆正则量词 `{1,3}` 中的逗号；
/// 返回值保持原有录入顺序并去重。
pub fn parse_custom_rule_payloads(rule_type: &str, payload: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for raw_line in payload.lines() {
        let trimmed_line = raw_line.trim();
        if trimmed_line.is_empty() {
            continue;
        }
        if rule_type == "domain_regex" {
            if seen.insert(trimmed_line.to_string()) {
                result.push(trimmed_line.to_string());
            }
            continue;
        }

        // 非正则类型支持在行内使用 # 添加注释
        let clean_line = trimmed_line.split('#').next().unwrap_or("").trim();
        if clean_line.is_empty() {
            continue;
        }

        for token in clean_line.split(|c: char| {
            c == ',' || c == '，' || c == '、' || c == ';' || c == '；' || c.is_whitespace()
        }) {
            let item = token.trim();
            if !item.is_empty() && seen.insert(item.to_string()) {
                result.push(item.to_string());
            }
        }
    }

    result
}

/// 校验单条自定义规则：类型白名单 + 出站集合 + 多条目非空 + 正则逐条可编译
fn validate_custom_rule(rule: &CustomRuleItem) -> Result<(), AppError> {
    if !VALID_RULE_TYPES.contains(&rule.rule_type.as_str()) {
        return Err(AppError::Validation(format!(
            "无效的规则类型: {}（允许: {}）",
            rule.rule_type,
            VALID_RULE_TYPES.join(" / ")
        )));
    }
    let payloads = parse_custom_rule_payloads(&rule.rule_type, &rule.payload);
    if payloads.is_empty() {
        return Err(AppError::Validation("规则匹配内容不能为空".to_string()));
    }
    validate_outbound_tag(&rule.outbound_tag)?;
    // domain_regex 类型在保存前逐条用 regex 编译校验，防止坏正则进入 config.json 导致内核启动失败
    if rule.rule_type == "domain_regex" {
        for item in &payloads {
            if let Err(e) = regex::Regex::new(item) {
                return Err(AppError::Validation(format!(
                    "domain_regex 正则表达式 [{}] 无效: {}",
                    item, e
                )));
            }
        }
    }
    // ip_cidr 类型保存前逐条校验地址与前缀长度，坏网段同样会让内核拒载整份配置
    if rule.rule_type == "ip_cidr" {
        for item in &payloads {
            if !is_valid_cidr(item) {
                return Err(AppError::Validation(format!(
                    "ip_cidr 条目 [{}] 无效: 应为 地址/前缀 形式（如 91.108.4.0/22 或 2001:b28:f23d::/48）",
                    item
                )));
            }
        }
    }
    // rule_set 类型保存前逐条校验自建短名或 HTTPS .srs 链接
    if rule.rule_type == "rule_set" {
        let config_dir = crate::get_config_dir();
        for item in &payloads {
            if crate::core::config_builder::resolve_custom_rule_set_entry(item, &config_dir).is_none() {
                return Err(AppError::Validation(format!(
                    "rule_set 条目 [{}] 无效: 应为自建规则集标识（如 gemini、openai）或合法的 https://...srs 链接",
                    item
                )));
            }
        }
    }
    Ok(())
}

/// 校验单个 ip_cidr 条目：合法 IPv4/IPv6 地址 + 十进制前缀长度（必须带 `/`，与内核 netip.ParsePrefix 一致）
fn is_valid_cidr(entry: &str) -> bool {
    let Some((addr, prefix)) = entry.split_once('/') else {
        return false;
    };
    if prefix.is_empty()
        || !prefix.chars().all(|c| c.is_ascii_digit())
        || (prefix.len() > 1 && prefix.starts_with('0'))
    {
        return false;
    }
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => prefix <= 32,
        Ok(std::net::IpAddr::V6(_)) => prefix <= 128,
        Err(_) => false,
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AppRuleItem {
    pub process_name: String,
    pub outbound_tag: String,
}

/// 获取当前系统活跃应用进程列表
#[tauri::command]
pub async fn routing_get_processes() -> Result<ApiResponse<Vec<SystemProcess>>, AppError> {
    let list = get_active_processes();
    Ok(ApiResponse::ok(list))
}

/// 扫描本地已安装应用程序列表（用于手动选择分流应用）
#[tauri::command]
pub async fn routing_get_installed_apps() -> Result<ApiResponse<Vec<InstalledAppInfo>>, AppError> {
    let list = tokio::task::spawn_blocking(get_installed_apps)
        .await
        .map_err(|e| AppError::Unknown(format!("扫描本地应用任务失败: {}", e)))?;
    Ok(ApiResponse::ok(list))
}

/// 弹出系统原生文件选择对话框挑选本地应用，用户取消时返回 None
#[tauri::command]
pub async fn routing_pick_local_app() -> Result<ApiResponse<Option<InstalledAppInfo>>, AppError> {
    let res = tokio::task::spawn_blocking(pick_local_application)
        .await
        .map_err(|e| AppError::Unknown(format!("打开应用选择窗口失败: {}", e)))?;
    match res {
        Ok(app_opt) => Ok(ApiResponse::ok(app_opt)),
        Err(msg) => Ok(ApiResponse::err(AppError::Validation(msg), 400)),
    }
}

/// 提取指定可执行文件的原生系统应用图标 (PNG Base64)
#[tauri::command]
pub fn routing_get_process_icon(process_path: String) -> ApiResponse<Option<String>> {
    let icon = crate::system::process::get_native_app_icon(&process_path);
    ApiResponse::ok(icon)
}

/// 获取 app-rules.json 持久化路径
pub fn get_app_rules_path() -> std::path::PathBuf {
    crate::get_config_dir().join("app-rules.json")
}

/// 内部加载应用分流规则函数（供配置生成器与设置重构函数复用）
pub fn load_app_rules_internal() -> HashMap<String, String> {
    let rules_file = get_app_rules_path();
    if !rules_file.exists() {
        return HashMap::new();
    }
    let content = crate::fs_utils::read_to_string_strip_bom(&rules_file).unwrap_or_else(|_| "{}".to_string());
    serde_json::from_str(&content).unwrap_or_default()
}

/// 获取已保存的 App-Matrix 进程规则
#[tauri::command]
pub async fn routing_get_app_rules(
    _app_handle: AppHandle,
) -> Result<ApiResponse<HashMap<String, String>>, AppError> {
    Ok(ApiResponse::ok(load_app_rules_internal()))
}

/// 保存单个应用的进程分流规则
#[tauri::command]
pub async fn routing_save_app_rule(
    app_handle: AppHandle,
    process_name: String,
    outbound_tag: String,
) -> Result<ApiResponse<()>, AppError> {
    info!("设置应用 [{}] 绑定出站: {}", process_name, outbound_tag);
    // 进程名也做基础校验（去首尾空白，防空白名污染规则文件）
    let process_name = process_name.trim().to_string();
    if process_name.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("进程名不能为空".to_string()),
            400,
        ));
    }
    let outbound_tag = outbound_tag.trim().to_string();
    if let Err(e) = validate_outbound_tag(&outbound_tag) {
        return Ok(ApiResponse::err(e, 400));
    }
    let config_dir = crate::get_config_dir();
    let _ = fs::create_dir_all(&config_dir);
    let rules_file = get_app_rules_path();

    let mut map = load_app_rules_internal();

    if outbound_tag.is_empty() || outbound_tag == "default" {
        map.remove(&process_name);
    } else {
        map.insert(process_name, outbound_tag);
    }

    // 原子写入 app-rules.json（先写 tmp 再 rename，避免截断损坏）
    let json_str = serde_json::to_string_pretty(&map)
        .map_err(|e| AppError::Config(format!("序列化应用分流规则失败: {}", e)))?;
    crate::fs_utils::atomic_write(&rules_file, json_str.as_bytes())
        .map_err(|e| AppError::Config(format!("写入应用分流规则失败: {}", e)))?;

    // 重新根据最新 app-rules 重建 config.json（失败记录详情，不再静默丢弃）
    if let Err(e) = crate::commands::settings::rebuild_config_from_settings(&app_handle) {
        log::error!(
            "[routing] 重建 config.json 失败（应用分流规则可能未生效）: {}",
            e
        );
    }

    // 若内核正在运行，通过统一自愈流程让新 config.json 生效
    // （sing-box 无运行时配置热重载 API：PUT /configs 恒 204 空实现）
    let running_res = crate::commands::settings::core_query_running(app_handle.clone()).await;
    if running_res.data.unwrap_or(false) {
        if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
            log::error!(
                "[routing] 规则已保存但内核重启失败（下次启动自动生效）: {}",
                e
            );
        }
        info!("应用分流规则已更新并同步至 sing-box");
    }

    Ok(ApiResponse::ok(()))
}

/// 自定义分流规则项模型
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CustomRuleItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>, // 规则/域名组名称（选填，多条目规则时用于展示组名）
    pub rule_type: String,    // "domain" | "domain_suffix" | "domain_keyword" | "domain_regex" | "ip_cidr"
    pub payload: String,      // 匹配内容（支持多行/逗号分隔录入多个表达式）
    pub outbound_tag: String, // "proxy" | "direct" | "block" | 节点名称
    pub enabled: bool,
    pub description: Option<String>,
}

/// 获取 custom-rules.json 持久化路径
pub fn get_custom_rules_path() -> std::path::PathBuf {
    crate::get_config_dir().join("custom-rules.json")
}

/// 内部加载自定义分流规则函数（供配置生成器复用）
pub fn load_custom_rules_internal() -> Vec<CustomRuleItem> {
    let rules_file = get_custom_rules_path();
    if !rules_file.exists() {
        return Vec::new();
    }
    let content = crate::fs_utils::read_to_string_strip_bom(&rules_file).unwrap_or_else(|_| "[]".to_string());
    serde_json::from_str(&content).unwrap_or_default()
}

/// 内部保存自定义规则并触发配置重建与热重载
async fn save_custom_rules_internal(
    app_handle: &AppHandle,
    rules: &[CustomRuleItem],
) -> Result<(), AppError> {
    // 保存前逐条校验：类型白名单 + 出站集合 + 正则可编译
    for rule in rules {
        if rule.enabled {
            validate_custom_rule(rule)?;
        }
    }

    let config_dir = crate::get_config_dir();
    let _ = fs::create_dir_all(&config_dir);
    let rules_file = get_custom_rules_path();

    let json_str = serde_json::to_string_pretty(rules)
        .map_err(|e| AppError::Config(format!("序列化自定义规则失败: {}", e)))?;
    crate::fs_utils::atomic_write(&rules_file, json_str.as_bytes())
        .map_err(|e| AppError::Config(format!("写入自定义规则失败: {}", e)))?;

    // 若存在新增的 rule_set 规则，先尝试拉取缺失的 .srs 缓存再重建配置（拉取失败不阻断保存）
    let _ = crate::commands::subscription::ensure_custom_rule_sets_downloaded(rules).await;

    // 重新根据最新规则重建 config.json（失败记录详情，不再静默丢弃）
    if let Err(e) = crate::commands::settings::rebuild_config_from_settings(app_handle) {
        log::error!(
            "[routing] 重建 config.json 失败（自定义规则可能未生效）: {}",
            e
        );
    }

    // 若内核正在运行，通过统一自愈流程让新 config.json 生效
    // （sing-box 无运行时配置热重载 API：PUT /configs 恒 204 空实现）
    let running_res = crate::commands::settings::core_query_running(app_handle.clone()).await;
    if running_res.data.unwrap_or(false) {
        if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
            log::error!(
                "[routing] 规则已保存但内核重启失败（下次启动自动生效）: {}",
                e
            );
        }
        info!("自定义分流规则已更新并同步至 sing-box");
    }

    Ok(())
}

/// 获取所有自定义分流规则
#[tauri::command]
pub async fn routing_get_custom_rules(
    _app_handle: AppHandle,
) -> Result<ApiResponse<Vec<CustomRuleItem>>, AppError> {
    Ok(ApiResponse::ok(load_custom_rules_internal()))
}

/// 批量保存/排序自定义分流规则
#[tauri::command]
pub async fn routing_save_custom_rules(
    app_handle: AppHandle,
    rules: Vec<CustomRuleItem>,
) -> Result<ApiResponse<()>, AppError> {
    save_custom_rules_internal(&app_handle, &rules).await?;
    Ok(ApiResponse::ok(()))
}

/// 添加或更新单条自定义规则
#[tauri::command]
pub async fn routing_add_custom_rule(
    app_handle: AppHandle,
    rule: CustomRuleItem,
) -> Result<ApiResponse<()>, AppError> {
    let mut rules = load_custom_rules_internal();
    if let Some(pos) = rules.iter().position(|r| r.id == rule.id) {
        rules[pos] = rule;
    } else {
        rules.push(rule);
    }
    save_custom_rules_internal(&app_handle, &rules).await?;
    Ok(ApiResponse::ok(()))
}

/// 删除单条自定义规则
#[tauri::command]
pub async fn routing_delete_custom_rule(
    app_handle: AppHandle,
    id: String,
) -> Result<ApiResponse<()>, AppError> {
    info!("[routing] 删除自定义分流规则: {}", id);
    let mut rules = load_custom_rules_internal();
    rules.retain(|r| r.id != id);
    save_custom_rules_internal(&app_handle, &rules).await?;
    Ok(ApiResponse::ok(()))
}

/// 分流规则导出文件格式（App-Matrix + 自定义规则全量备份）
#[derive(Debug, Serialize, Deserialize)]
pub struct RoutingExport {
    pub version: u32,
    /// 导出时间（毫秒）
    pub exported_at: i64,
    /// App-Matrix 进程分流规则（进程名 -> 出站 tag）
    pub app_rules: HashMap<String, String>,
    /// 自定义分流规则
    pub custom_rules: Vec<CustomRuleItem>,
}

/// 导出全部分流规则为 JSON 字符串（前端拿去写文件/剪贴板）
#[tauri::command]
pub async fn routing_export_rules() -> Result<ApiResponse<String>, AppError> {
    let export = RoutingExport {
        version: 1,
        exported_at: chrono::Utc::now().timestamp_millis(),
        app_rules: load_app_rules_internal(),
        custom_rules: load_custom_rules_internal(),
    };
    match serde_json::to_string_pretty(&export) {
        Ok(json) => Ok(ApiResponse::ok(json)),
        Err(e) => Ok(ApiResponse::err(format!("序列化导出数据失败: {}", e), 500)),
    }
}

/// 导入分流规则 JSON（与现有规则按 id/进程名合并去重，不覆盖未提及的既有规则）
///
/// 导入校验失败的单条跳过并计入 skipped，全部失败返回错误；
/// merge=true 时合并（默认），merge=false 时整体替换现有规则。
#[tauri::command]
pub async fn routing_import_rules(
    app_handle: AppHandle,
    json_content: String,
    merge: Option<bool>,
) -> Result<ApiResponse<(usize, usize)>, AppError> {
    let merge = merge.unwrap_or(true);
    let data: RoutingExport = serde_json::from_str(json_content.trim())
        .map_err(|e| AppError::Validation(format!("导入文件格式错误: {}", e)))?;

    if data.version != 1 {
        return Ok(ApiResponse::err(
            format!("不支持的导出版本: {}", data.version),
            400,
        ));
    }

    // ---- 自定义规则：逐条校验后合并/替换 ----
    let mut custom_rules = if merge {
        load_custom_rules_internal()
    } else {
        Vec::new()
    };
    let mut imported_count = 0usize;
    let mut skipped = 0usize;
    for rule in data.custom_rules {
        // 校验失败的条目跳过（导入文件可能来自外部，不可信）
        if validate_custom_rule(&rule).is_err() {
            skipped += 1;
            continue;
        }
        // 合并语义：同 id 覆盖，否则追加
        if let Some(pos) = custom_rules.iter().position(|r| r.id == rule.id) {
            custom_rules[pos] = rule;
        } else {
            custom_rules.push(rule);
        }
        imported_count += 1;
    }

    // ---- App-Matrix：进程名去重合并（导入值覆盖同进程现有值）----
    let mut app_rules = if merge {
        load_app_rules_internal()
    } else {
        HashMap::new()
    };
    for (proc, outbound) in data.app_rules {
        if !proc.is_empty() && !outbound.is_empty() {
            app_rules.insert(proc, outbound);
            imported_count += 1;
        } else {
            skipped += 1;
        }
    }

    if imported_count == 0 {
        return Ok(ApiResponse::err(
            format!("导入完成但无有效规则（跳过 {} 条）", skipped),
            400,
        ));
    }

    // 持久化：App-Matrix 走原子写，自定义规则走统一保存（含校验+重建+热重载）
    if !app_rules.is_empty() {
        let app_rules_path = get_app_rules_path();
        let json_str = serde_json::to_string_pretty(&app_rules)
            .map_err(|e| AppError::Config(format!("序列化进程规则失败: {}", e)))?;
        crate::fs_utils::atomic_write(&app_rules_path, json_str.as_bytes())
            .map_err(|e| AppError::Config(format!("写入进程规则失败: {}", e)))?;
    }
    save_custom_rules_internal(&app_handle, &custom_rules).await?;

    info!(
        "[routing] 规则导入完成: 导入 {} 条, 跳过 {} 条",
        imported_count, skipped
    );
    Ok(ApiResponse::ok((imported_count, skipped)))
}

/// 对比新旧 custom_group_rules，按稳定 id 收集发生改名的自定义分组映射 (old_outbound_tag, new_outbound_tag)
pub fn collect_custom_group_renames(
    old_groups: &[serde_json::Value],
    new_groups: &[serde_json::Value],
) -> Vec<(String, String)> {
    let mut old_by_id: HashMap<&str, &str> = HashMap::new();
    for item in old_groups {
        let Some(id) = item.get("id").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if !id.is_empty() && !name.is_empty() {
            old_by_id.insert(id, name);
        }
    }

    let mut renames = Vec::new();
    for item in new_groups {
        let Some(id) = item.get("id").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        let Some(new_name) = item.get("name").and_then(|v| v.as_str()).map(str::trim) else {
            continue;
        };
        if id.is_empty() || new_name.is_empty() {
            continue;
        }
        if let Some(&old_name) = old_by_id.get(id) {
            if old_name != new_name {
                renames.push((
                    format!("custom-{}", old_name),
                    format!("custom-{}", new_name),
                ));
            }
        }
    }
    renames
}

/// 批量改写自定义规则中命中的出站 tag（单趟查表，安全支持两分组互换名称）
fn rewrite_custom_rule_outbounds(
    rules: &mut [CustomRuleItem],
    tag_map: &HashMap<String, String>,
) -> usize {
    let mut updated = 0;
    for rule in rules {
        if let Some(new_tag) = tag_map.get(&rule.outbound_tag) {
            rule.outbound_tag = new_tag.clone();
            updated += 1;
        }
    }
    updated
}

/// 批量改写应用进程分流规则中命中的出站 tag
fn rewrite_app_rule_outbounds(
    rules: &mut HashMap<String, String>,
    tag_map: &HashMap<String, String>,
) -> usize {
    let mut updated = 0;
    for outbound in rules.values_mut() {
        if let Some(new_tag) = tag_map.get(outbound.as_str()) {
            *outbound = new_tag.clone();
            updated += 1;
        }
    }
    updated
}

/// 自定义分组改名时，联动同步更新 custom-rules.json 与 app-rules.json 中的出站引用
/// 在 rebuild_config_from_settings 之前调用，确保内核配置立即可见新出站名
pub fn cascade_custom_group_renames(
    old_groups: &[serde_json::Value],
    new_groups: &[serde_json::Value],
) -> Result<(usize, usize), String> {
    let renames = collect_custom_group_renames(old_groups, new_groups);
    if renames.is_empty() {
        return Ok((0, 0));
    }

    let tag_map: HashMap<String, String> = renames.into_iter().collect();

    let mut custom_rules = load_custom_rules_internal();
    let custom_updated = rewrite_custom_rule_outbounds(&mut custom_rules, &tag_map);
    if custom_updated > 0 {
        let json_str = serde_json::to_string_pretty(&custom_rules)
            .map_err(|e| format!("序列化自定义分流规则失败: {}", e))?;
        crate::fs_utils::atomic_write(&get_custom_rules_path(), json_str.as_bytes())
            .map_err(|e| format!("写入自定义分流规则失败: {}", e))?;
    }

    let mut app_rules = load_app_rules_internal();
    let app_updated = rewrite_app_rule_outbounds(&mut app_rules, &tag_map);
    if app_updated > 0 {
        let json_str = serde_json::to_string_pretty(&app_rules)
            .map_err(|e| format!("序列化应用分流规则失败: {}", e))?;
        crate::fs_utils::atomic_write(&get_app_rules_path(), json_str.as_bytes())
            .map_err(|e| format!("写入应用分流规则失败: {}", e))?;
    }

    if custom_updated > 0 || app_updated > 0 {
        info!(
            "[routing] 自定义分组改名已联动更新出站引用: custom-rules {} 条, app-rules {} 条",
            custom_updated, app_updated
        );
    }

    Ok((custom_updated, app_updated))
}

/// 提取域名的顶级可注册主域名后缀（供前端快捷分流建议复用）
#[tauri::command]
pub fn routing_extract_parent_domain(domain: String) -> ApiResponse<Option<String>> {
    let suffix = crate::core::config_builder::extract_registrable_parent_suffix(&domain);
    ApiResponse::ok(suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidr_rule(payload: &str) -> CustomRuleItem {
        CustomRuleItem {
            id: "t".to_string(),
            name: None,
            rule_type: "ip_cidr".to_string(),
            payload: payload.to_string(),
            // direct 属于基础出站白名单，校验不依赖磁盘上的 config.json
            outbound_tag: "direct".to_string(),
            enabled: true,
            description: None,
        }
    }

    #[test]
    fn is_valid_cidr_accepts_telegram_and_bad_inputs_are_rejected() {
        assert!(is_valid_cidr("91.108.4.0/22"));
        assert!(is_valid_cidr("0.0.0.0/0"));
        assert!(is_valid_cidr("2001:b28:f23d::/48"));
        assert!(is_valid_cidr("2001:db8::1/128"));

        assert!(!is_valid_cidr("91.108.4.0"));
        assert!(!is_valid_cidr("91.108.4.0/33"));
        assert!(!is_valid_cidr("91.108.4.0/022"));
        assert!(!is_valid_cidr("91.108.4.0/-1"));
        assert!(!is_valid_cidr("91.108.4.0/"));
        assert!(!is_valid_cidr("91.108.4.0/22/1"));
        assert!(!is_valid_cidr("256.1.1.1/24"));
        assert!(!is_valid_cidr("2001:b28:f23d::/129"));
        assert!(!is_valid_cidr("not-an-ip/24"));
        assert!(!is_valid_cidr("91.108.4.0 /22"));
    }

    #[test]
    fn collect_custom_group_renames_tracks_id_changes_and_swaps() {
        let old_groups = vec![
            serde_json::json!({ "id": "g1", "name": "新加坡GPT组" }),
            serde_json::json!({ "id": "g2", "name": "日本组" }),
            serde_json::json!({ "id": "g3", "name": "未改名" }),
        ];
        let new_groups = vec![
            serde_json::json!({ "id": "g1", "name": "新加坡" }),
            serde_json::json!({ "id": "g2", "name": "新加坡GPT组" }),
            serde_json::json!({ "id": "g3", "name": "未改名" }),
            serde_json::json!({ "id": "g4", "name": "新增组" }),
        ];
        let renames = collect_custom_group_renames(&old_groups, &new_groups);
        assert_eq!(
            renames,
            vec![
                ("custom-新加坡GPT组".to_string(), "custom-新加坡".to_string()),
                ("custom-日本组".to_string(), "custom-新加坡GPT组".to_string()),
            ]
        );

        let tag_map: HashMap<String, String> = renames.into_iter().collect();
        let mut custom_rules = vec![
            CustomRuleItem {
                id: "r1".to_string(),
                name: Some("OpenAI".to_string()),
                rule_type: "rule_set".to_string(),
                payload: "openai".to_string(),
                outbound_tag: "custom-新加坡GPT组".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "r2".to_string(),
                name: Some("JP".to_string()),
                rule_type: "domain_suffix".to_string(),
                payload: "example.jp".to_string(),
                outbound_tag: "custom-日本组".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "r3".to_string(),
                name: None,
                rule_type: "domain_suffix".to_string(),
                payload: "example.com".to_string(),
                outbound_tag: "proxy".to_string(),
                enabled: true,
                description: None,
            },
        ];
        assert_eq!(rewrite_custom_rule_outbounds(&mut custom_rules, &tag_map), 2);
        assert_eq!(custom_rules[0].outbound_tag, "custom-新加坡");
        assert_eq!(custom_rules[1].outbound_tag, "custom-新加坡GPT组");
        assert_eq!(custom_rules[2].outbound_tag, "proxy");

        let mut app_rules = HashMap::from([
            ("ChatGPT.exe".to_string(), "custom-新加坡GPT组".to_string()),
            ("Chrome.exe".to_string(), "direct".to_string()),
        ]);
        assert_eq!(rewrite_app_rule_outbounds(&mut app_rules, &tag_map), 1);
        assert_eq!(app_rules.get("ChatGPT.exe").map(String::as_str), Some("custom-新加坡"));
        assert_eq!(app_rules.get("Chrome.exe").map(String::as_str), Some("direct"));
    }

    #[test]
    fn validate_custom_rule_blocks_bad_cidr_and_allows_valid_group() {
        assert!(validate_custom_rule(&cidr_rule("91.108.4.0/22\n2001:b28:f23d::/48")).is_ok());
        assert!(validate_custom_rule(&cidr_rule("91.108.4.0/22\n# 注释\n91.108.4.0/40")).is_err());
        assert!(validate_custom_rule(&cidr_rule("   ")).is_err());
    }
}
