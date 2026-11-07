/// 文件系统工具：原子写入与持久化串行化
/// 作者: TanXiang
///
/// 所有 JSON 持久化（settings.json / subscriptions.json / config.json）
/// 必须通过本模块写入，避免"截断重写"中途崩溃导致文件损坏。
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// 全局持久化锁：串行化 settings / subscriptions 的读-改-写事务，
/// 防止托盘菜单、前端并发保存、自动更新调度器互相覆盖。
static PERSIST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn persist_lock() -> &'static Mutex<()> {
    PERSIST_LOCK.get_or_init(|| Mutex::new(()))
}

/// 获取持久化事务锁的守卫。锁中毒时强取（前持锁者已 panic，数据未损坏则继续）。
pub fn acquire_persist_lock() -> MutexGuard<'static, ()> {
    match persist_lock().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 原子写文件：先写入同目录临时文件，再 rename 原子替换。
/// rename 在同一文件系统内是原子操作；写入中途崩溃只会留下 .tmp 残留，不会损坏原文件。
pub fn atomic_write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "路径缺少父目录"))?;
    fs::create_dir_all(parent)?;
    let tmp_path = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// 便捷方法：原子写 JSON
pub fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let content = serde_json::to_string_pretty(value)
        .map_err(|e| format!("序列化失败: {}", e))?;
    atomic_write(path, content.as_bytes()).map_err(|e| format!("写入 {:?} 失败: {}", path, e))
}

/// 读取文本文件并自动剥除 UTF-8 BOM（\u{feff}）
/// 作者: TanXiang
///
/// Windows 上用户通过 PowerShell、记事本或第三方工具编辑/重写 JSON 文件时，
/// 极易自动带上 UTF-8 BOM (0xEF, 0xBB, 0xBF)。serde_json 遇到 BOM 时会报
/// `expected value at line 1 column 1` 错误导致解析中断。本函数保证剥除 BOM。
pub fn read_to_string_strip_bom<P: AsRef<Path>>(path: P) -> std::io::Result<String> {
    let s = fs::read_to_string(path)?;
    Ok(s.strip_prefix('\u{feff}').unwrap_or(&s).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_and_replaces() {
        let dir = std::env::temp_dir().join("auroweave_fs_utils_test");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        atomic_write(&path, b"{\"a\":1}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\":1}");
        atomic_write(&path, b"{\"a\":2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\":2}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_read_to_string_strip_bom() {
        let dir = std::env::temp_dir().join("auroweave_fs_utils_bom_test");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("with_bom.json");

        // 写入带 UTF-8 BOM 的字节流: EF BB BF + {"ok":true}
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice(b"{\"ok\":true}");
        fs::write(&path, &bom_bytes).unwrap();

        // 验证标准 read_to_string 包含 BOM 导致 serde 失败
        let raw = fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&raw).is_err());

        // 验证安全读取函数成功剥除 BOM 并解析成功
        let stripped = read_to_string_strip_bom(&path).unwrap();
        assert!(!stripped.starts_with('\u{feff}'));
        let parsed: serde_json::Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["ok"], true);

        let _ = fs::remove_dir_all(&dir);
    }
}
