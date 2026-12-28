/// Sing-box 二进制的唯一权威路径模块
///
/// 背景：历史上"内核放在哪、叫什么名字"散落在 5 处独立实现
/// （sidecar 暂存、GUI 在线升级、服务安装、服务自更新、服务侧查找），
/// 各自拼 `.../bin` 并各写各的文件名，导致：
///   - GUI 升级写 `sing-box-1.14.3`，服务 updater 却只认 `sing-box.exe`，
///     manifest 自更新会把旧版本盖回去，与 GUI 升级互相打架；
///   - 每次升级新建文件而不回收旧文件，bin/ 单调膨胀（实测 84MB→160MB）；
///   - service 模式（Windows）内核由 AuroDaemon 托管，GUI 却按本地子进程
///     的方式去 kill，压根停不掉，替换必然因文件占用而失败。
///
/// 本模块把"目录"与"文件名"两个决策收敛为唯一真源，其余代码一律派生使用。
/// 命名规则统一为 **`sing-box-<version>`**（与 scripts/download-singbox.ts
/// 的部署约定一致），读取侧统一走 `resolve_core_binary`。
///
/// 重要：GUI 与服务端（AuroDaemon）共用同一份数据根目录，因此两边
/// 看到的是同一个 bin/，这是"GUI 写 staging + manifest、服务重启时自更新"
/// 能够成立的前提。
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// 内核二进制所在目录（各平台统一）
///
/// 与 `get_data_root()` 保持一致：Windows %ProgramData%\Auroweave\bin、
/// macOS ~/Library/Application Support/Auroweave/bin、Linux /var/lib/Auroweave/bin。
pub fn bin_dir() -> PathBuf {
    crate::get_data_root().join("bin")
}

/// 版本号合法性：只允许数字与点，且必须以数字开头
///
/// 该字符串会被拼进文件路径，必须拒绝 `../`、空格、分号等穿越/注入字符。
pub fn is_valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.chars().all(|c| c.is_ascii_digit() || c == '.')
        && v.starts_with(|c: char| c.is_ascii_digit())
}

/// 解析语义化版本三元组 `(major, minor, patch)`（忽略前导 `v`/`V` 与预发布后缀）
pub(crate) fn parse_semver_tuple(ver: &str) -> Option<(u32, u32, u32)> {
    let s = ver.trim().trim_start_matches(['v', 'V']);
    let mut parts = s
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty());
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// 从内核文件名提取版本号（兼容 `sing-box-1.14.0` 等历史带版本号命名；无后缀的 `sing-box` 返回 `None`）
fn extract_version_from_filename(path: &Path) -> Option<(u32, u32, u32)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    let rest = lower.strip_prefix("sing-box-")?;
    parse_semver_tuple(rest)
}

/// 按 `(路径, 文件大小, 修改时间)` 缓存内核实测版本号，避免每次调用都 fork 子进程
fn probe_binary_version_cached(path: &Path) -> Option<(u32, u32, u32)> {
    static VERSION_CACHE: OnceLock<
        Mutex<HashMap<(PathBuf, u64, SystemTime), Option<(u32, u32, u32)>>>,
    > = OnceLock::new();

    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let key = (path.to_path_buf(), len, mtime);

    let cache = VERSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied() {
        return cached;
    }

    let mut cmd = std::process::Command::new(path);
    cmd.arg("version");
    crate::system::process::hide_window(&mut cmd);

    let probed = cmd.output().ok().and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("sing-box version ") {
                if let Some(ver) = rest.split_whitespace().next().and_then(parse_semver_tuple) {
                    return Some(ver);
                }
            }
        }
        None
    });

    let resolved = probed.or_else(|| extract_version_from_filename(path));
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, resolved);
    resolved
}

/// 统一的内核可执行文件名（跨平台与各生命周期统一移除版本号后缀）
/// Windows 为 `sing-box.exe`，Unix/macOS/Linux 为 `sing-box`
pub fn core_file_name(_version: &str) -> String {
    if cfg!(target_os = "windows") {
        "sing-box.exe".to_string()
    } else {
        "sing-box".to_string()
    }
}

/// 根据当前可执行文件路径推导应用包内随附的资源目录（如 macOS `.app/Contents/Resources/sidecar-bin/<arch>`）
fn bundled_resources_core_dirs(exe_path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Some(contents_dir) = exe_path.parent().and_then(|p| p.parent()) {
            if contents_dir.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                let base = contents_dir.join("Resources").join("sidecar-bin");
                #[cfg(target_arch = "aarch64")]
                let arches = ["macos-arm64", "macos-amd64"];
                #[cfg(not(target_arch = "aarch64"))]
                let arches = ["macos-amd64", "macos-arm64"];
                for arch in arches {
                    dirs.push(base.join(arch));
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(exe_dir) = exe_path.parent() {
            dirs.push(exe_dir.join("sidecar-bin").join("windows-x64"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(exe_dir) = exe_path.parent() {
            let base = exe_dir.join("sidecar-bin");
            #[cfg(target_arch = "aarch64")]
            let arches = ["linux-aarch64", "linux-x86_64"];
            #[cfg(not(target_arch = "aarch64"))]
            let arches = ["linux-x86_64", "linux-aarch64"];
            for arch in arches {
                dirs.push(base.join(arch));
            }
        }
    }
    dirs
}

/// 推导应用包内随附的预编译 `.srs` 规则集目录（macOS `.app/Contents/Resources/rulesets`，
/// Windows/Linux `<exe_dir>/rulesets`，以及本地开发目录 `src-tauri/bundled-rulesets`）
pub fn find_bundled_ruleset(file_stem: &str) -> Option<PathBuf> {
    let filename = format!("{}.srs", file_stem);
    let mut dirs = Vec::new();

    if let Ok(exe_path) = std::env::current_exe() {
        #[cfg(target_os = "macos")]
        {
            if let Some(contents_dir) = exe_path.parent().and_then(|p| p.parent()) {
                if contents_dir.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                    dirs.push(contents_dir.join("Resources").join("rulesets"));
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Some(exe_dir) = exe_path.parent() {
                dirs.push(exe_dir.join("rulesets"));
            }
        }
    }

    // 本地开发环境回退目录
    dirs.push(PathBuf::from("src-tauri/bundled-rulesets"));
    dirs.push(PathBuf::from("bundled-rulesets"));

    dirs.into_iter()
        .map(|d| d.join(&filename))
        .find(|p| p.is_file())
}

/// 在给定目录列表中按顺序定位最新的内核本体（命中首个非空目录后即返回）
fn latest_core_in_dirs(dirs: &[PathBuf]) -> Option<(PathBuf, SystemTime)> {
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut latest_path: Option<PathBuf> = None;
        let mut latest_time = SystemTime::UNIX_EPOCH;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name() else { continue };
            if !is_core_file_name(&name.to_string_lossy()) {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path) {
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if latest_path.is_none() || modified > latest_time {
                    latest_time = modified;
                    latest_path = Some(path);
                }
            }
        }
        if let Some(path) = latest_path {
            return Some((path, latest_time));
        }
    }
    None
}

/// 在应用包随附内核与数据目录已安装内核之间择优：
/// - 两者均有版本号时，仅当打包版本严格更新（`bundled > installed`）才升级，
///   同版本或在线升级过更高版本时优先保留已赋权的 `bin/` 内核，避免重复拷文件与重弹密码框；
/// - 任一方缺失版本号时按修改时间比对（仅当 `bundled > installed` 才替换）。
fn select_preferred_by_version_and_mtime(
    bundled: (PathBuf, Option<(u32, u32, u32)>, SystemTime),
    installed: (PathBuf, Option<(u32, u32, u32)>, SystemTime),
) -> PathBuf {
    let (bundled_path, bundled_ver, bundled_mtime) = bundled;
    let (installed_path, installed_ver, installed_mtime) = installed;
    match (bundled_ver, installed_ver) {
        (Some(bv), Some(iv)) => {
            if bv > iv {
                bundled_path
            } else {
                installed_path
            }
        }
        _ => {
            if bundled_mtime > installed_mtime {
                bundled_path
            } else {
                installed_path
            }
        }
    }
}

/// 读取侧唯一入口：解析当前应当使用的内核二进制
///
/// 优先级：
///   1. 开发环境 `src-tauri/sidecar-bin/` 或 `sidecar-bin/`（命中即返回，确保本地开发与测试覆盖生效）
///   2. 生产环境比较「应用包随附内核（exe 同目录 / `.app/Contents/Resources/sidecar-bin/`）」
///      与「数据根 `bin/` 已安装内核」，按版本（次选 mtime）择优，兼顾 App 升级同步与在线更新不降级。
pub fn resolve_core_binary() -> Option<PathBuf> {
    let mut dev_dirs: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        dev_dirs.push(PathBuf::from("src-tauri/sidecar-bin/windows-x64"));
        dev_dirs.push(PathBuf::from("sidecar-bin/windows-x64"));
    }
    #[cfg(target_os = "macos")]
    {
        dev_dirs.push(PathBuf::from("src-tauri/sidecar-bin/macos-arm64"));
        dev_dirs.push(PathBuf::from("src-tauri/sidecar-bin/macos-amd64"));
        dev_dirs.push(PathBuf::from("sidecar-bin/macos-arm64"));
        dev_dirs.push(PathBuf::from("sidecar-bin/macos-amd64"));
    }
    #[cfg(target_os = "linux")]
    {
        dev_dirs.push(PathBuf::from("src-tauri/sidecar-bin/linux-x86_64"));
        dev_dirs.push(PathBuf::from("src-tauri/sidecar-bin/linux-aarch64"));
        dev_dirs.push(PathBuf::from("sidecar-bin/linux-x86_64"));
        dev_dirs.push(PathBuf::from("sidecar-bin/linux-aarch64"));
    }

    let selected = if let Some((dev_path, _)) = latest_core_in_dirs(&dev_dirs) {
        dev_path
    } else {
        let mut bundled_dirs: Vec<PathBuf> = Vec::new();
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                bundled_dirs.push(exe_dir.to_path_buf());
            }
            bundled_dirs.extend(bundled_resources_core_dirs(&exe_path));
        }

        let bundled = latest_core_in_dirs(&bundled_dirs);
        let installed = latest_core_in_dirs(&[bin_dir()]);

        match (bundled, installed) {
            (Some((bp, bm)), Some((ip, im))) => {
                let bv = probe_binary_version_cached(&bp);
                let iv = probe_binary_version_cached(&ip);
                select_preferred_by_version_and_mtime((bp, bv, bm), (ip, iv, im))
            }
            (Some((bp, _)), None) => bp,
            (None, Some((ip, _))) => ip,
            (None, None) => return None,
        }
    };

    let abs = if selected.is_absolute() {
        selected
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&selected))
            .unwrap_or(selected)
    };
    Some(std::fs::canonicalize(&abs).unwrap_or(abs))
}

/// 写入侧唯一入口：安装内核（版本化命名）并按需回收历史版本
///
/// 顺序很重要：**先写新版本，确认落盘成功后再回收旧的**。
/// 反过来（先删后写）一旦写入失败，用户就彻底没有可回退的内核了。
///
/// 注意：`fs::copy` 以新建文件方式写入，SUID 位必然丢失，
/// 需由调用方按需申请管理员授权恢复（见 SidecarManager::ensure_privileged_binary）。
/// 清理失败（常见于旧文件为 root 属主 + SUID）不视为错误，
/// 仅残留冗余文件，不影响功能。
pub fn install_core_binary(
    src: &Path,
    version: &str,
    keep: Option<&Path>,
) -> std::io::Result<PathBuf> {
    let dir = bin_dir();
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(core_file_name(version));

    std::fs::copy(src, &target)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&target)?.permissions();
        perms.set_mode(0o755);
        let _ = std::fs::set_permissions(&target, perms);
    }

    if let Some(keep) = keep {
        cleanup_stale_core_binaries(&dir, keep);
    }
    Ok(target)
}

/// 回收 bin/ 中的历史内核本体，保留 `keep` 指定的那个
///
/// 只删内核本体（由 `is_core_file_name` 判定），升级包/配置/日志不受影响。
/// 非递归：子目录不在管辖范围内。
pub fn cleanup_stale_core_binaries(bin_dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        let Some(name) = path.file_name() else { continue };
        if !is_core_file_name(&name.to_string_lossy()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(_) => log::info!("[core_paths] 已清理历史内核: {:?}", path),
            Err(e) => log::warn!(
                "[core_paths] 清理历史内核失败（可能需管理员权限，残留不影响功能）: {:?}: {}",
                path,
                e
            ),
        }
    }
}

/// 判断某个文件名是否"是内核本体"（用于识别待回收的历史版本）
///
/// 刻意排除压缩包与占位文件，避免清理时误伤。历史实现写死的
/// `sing-box`（无版本号）也计入——那正是早期升级留下的垃圾。
pub fn is_core_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".zip") || lower.ends_with(".txt") {
        return false;
    }
    if lower == "sing-box" || lower == "sing-box.exe" {
        return true;
    }
    lower.starts_with("sing-box-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_name_is_unified() {
        // 统一为固定无版本号命名，确保无论主内核还是探测内核，进程名与文件名始终一致
        if cfg!(target_os = "windows") {
            assert_eq!(core_file_name("1.14.2"), "sing-box.exe");
        } else {
            assert_eq!(core_file_name("1.14.2"), "sing-box");
        }
    }

    #[test]
    fn core_file_name_detection_covers_legacy_forms() {
        assert!(is_core_file_name("sing-box-1.14.2"));
        assert!(is_core_file_name("sing-box.exe"));
        // 早期实现遗留的无版本号文件——正是要回收的垃圾
        assert!(is_core_file_name("sing-box"));
        // 绝不能误判为内核，否则清理会误伤
        assert!(!is_core_file_name("sing-box-1.14.2-darwin-arm64.tar.gz"));
        assert!(!is_core_file_name("sing-box.zip"));
        assert!(!is_core_file_name("AuroDaemon.exe"));
        assert!(!is_core_file_name("config.json"));
        assert!(!is_core_file_name("README.txt"));
    }

    #[test]
    fn version_validation_rejects_path_traversal() {
        assert!(is_valid_version("1.14.2"));
        // 这些若被放行，会直接拼进文件路径
        assert!(!is_valid_version("1.14.2/../../etc"));
        assert!(!is_valid_version("1.14.2;rm"));
        assert!(!is_valid_version(""));
        assert!(!is_valid_version("v1.14.2"));
        assert!(!is_valid_version(".1"));
    }

    #[test]
    fn bin_dir_ends_with_bin() {
        let dir = bin_dir();
        let joined = dir
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("/");
        assert!(joined.ends_with("bin"), "实际: {}", joined);
        assert!(joined.contains("Auroweave"), "实际: {}", joined);
    }

    #[test]
    fn cleanup_keeps_new_version_and_reclaims_legacy() {
        // 真机回归：升级后 bin/ 从 84MB 涨到 160MB，旧内核永不回收
        let dir = std::env::temp_dir().join(format!("auroweave_paths_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "sing-box-1.14.0",
            "sing-box-1.14.1",
            "sing-box",
            "sing-box-1.14.2-darwin-arm64.tar.gz",
            "config.json",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let new_bin = dir.join("sing-box-1.14.2");
        std::fs::write(&new_bin, b"new").unwrap();

        cleanup_stale_core_binaries(&dir, &new_bin);

        assert!(new_bin.exists(), "新内核必须保留");
        assert!(!dir.join("sing-box-1.14.0").exists(), "旧内核应回收");
        assert!(!dir.join("sing-box-1.14.1").exists(), "旧内核应回收");
        assert!(!dir.join("sing-box").exists(), "无版本号残留应回收");
        assert!(dir.join("sing-box-1.14.2-darwin-arm64.tar.gz").exists(), "升级包不应误删");
        assert!(dir.join("config.json").exists(), "配置不应误删");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 与服务端 AuroDaemon 的命名规则必须逐字一致。
    ///
    /// 两个 crate 无法互相依赖（服务端是独立的 Windows-only 二进制），
    /// 因此这条一致性只能靠测试钉住：一旦 GUI 侧改了命名规则而
    /// 服务侧没跟上，GUI 在线升级写入的文件服务侧就认不出来，
    /// 表现为"升级显示成功，服务重启后又回退到旧内核"。
    #[test]
    fn naming_rule_matches_service_side_contract() {
        // AuroDaemon::utils::active_core_name 的期望值（两端统一为无版本号的固定文件名）
        let expected_stable = if cfg!(target_os = "windows") {
            "sing-box.exe"
        } else {
            "sing-box"
        };
        assert_eq!(core_file_name("1.14.2"), expected_stable);
        assert!(is_core_file_name(expected_stable));
    }

    #[test]
    fn parse_semver_tuple_and_filename_extraction() {
        assert_eq!(parse_semver_tuple("1.14.2"), Some((1, 14, 2)));
        assert_eq!(parse_semver_tuple("v1.14.0-beta.1"), Some((1, 14, 0)));
        assert_eq!(parse_semver_tuple("invalid"), None);

        assert_eq!(
            extract_version_from_filename(Path::new("/tmp/sing-box-1.14.0")),
            Some((1, 14, 0))
        );
        assert_eq!(
            extract_version_from_filename(Path::new("sing-box-1.14.2.exe")),
            Some((1, 14, 2))
        );
        assert_eq!(
            extract_version_from_filename(Path::new("/tmp/sing-box")),
            None
        );
    }

    #[test]
    fn bundled_resources_core_dirs_resolves_macos_app_bundle() {
        #[cfg(target_os = "macos")]
        {
            let dirs = bundled_resources_core_dirs(Path::new(
                "/Applications/Auroweave.app/Contents/MacOS/auroweave",
            ));
            assert!(
                dirs.contains(&PathBuf::from(
                    "/Applications/Auroweave.app/Contents/Resources/sidecar-bin/macos-arm64"
                )),
                "实际目录: {:?}",
                dirs
            );
            assert!(dirs.contains(&PathBuf::from(
                "/Applications/Auroweave.app/Contents/Resources/sidecar-bin/macos-amd64"
            )));
            // 非 .app 目录不应推导伪 Resources 路径
            assert!(
                bundled_resources_core_dirs(Path::new("/tmp/target/debug/auroweave")).is_empty()
            );
        }
    }

    #[test]
    fn preferred_core_selection_upgrades_old_and_keeps_equal_or_newer_installed() {
        let older_t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let newer_t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(200);
        let bundled = PathBuf::from("/Applications/Auroweave.app/Contents/Resources/sidecar-bin/macos-arm64/sing-box");
        let installed = PathBuf::from("/Users/tester/Library/Application Support/Auroweave/bin/sing-box-1.14.0");

        // 1. 应用包内核 (1.14.2) > bin/ 已安装旧核 (1.14.0) → 升级选择应用包内核
        assert_eq!(
            select_preferred_by_version_and_mtime(
                (bundled.clone(), Some((1, 14, 2)), older_t),
                (installed.clone(), Some((1, 14, 0)), newer_t),
            ),
            bundled
        );

        // 2. 同版本 (1.14.2 == 1.14.2) → 保留已赋权的 bin/ 内核，避免重复复制与重弹密码
        assert_eq!(
            select_preferred_by_version_and_mtime(
                (bundled.clone(), Some((1, 14, 2)), newer_t),
                (installed.clone(), Some((1, 14, 2)), older_t),
            ),
            installed
        );

        // 3. 在线升级过更新内核 (1.14.4 > 1.14.2) → 绝不降级
        assert_eq!(
            select_preferred_by_version_and_mtime(
                (bundled.clone(), Some((1, 14, 2)), newer_t),
                (installed.clone(), Some((1, 14, 4)), older_t),
            ),
            installed
        );

        // 4. 任一方无版本号时按修改时间兜底（仅当随附更新时升级）
        assert_eq!(
            select_preferred_by_version_and_mtime(
                (bundled.clone(), None, newer_t),
                (installed.clone(), Some((1, 14, 0)), older_t),
            ),
            bundled
        );
        assert_eq!(
            select_preferred_by_version_and_mtime(
                (bundled, None, older_t),
                (installed.clone(), Some((1, 14, 0)), newer_t),
            ),
            installed
        );
    }
}
