/// sing-box sidecar 生命周期管理
/// 作者: TanXiang
///
/// SidecarManager 负责 sing-box 子进程的完整生命周期管理：
///
/// - **启动流程** (`start`):
///   1. 检查当前状态，避免重复启动（Running/Starting 时幂等返回）
///   2. 通过 `resolve_binary_path` 多路径搜索定位 sing-box.exe
///   3. 使用 `tokio::process::Command` 拉起子进程，捕获 stdout/stderr
///   4. 轮询 `try_wait()` 检测早期退出（100ms 间隔、上限 15 次，可提前退出）
///   5. Windows 上绑定到 Job Object，确保随主进程退出
///   6. 更新状态为 Running
///
/// - **停止流程** (`stop`):
///   1. 发送 kill 信号终止子进程
///   2. 调用 wait()（带 3 秒超时兜底）回收子进程资源，避免僵尸进程与无限挂起
///   3. 更新状态为 Stopped
///
/// - **状态查询** (`get_status`):
///   使用 try_lock 非阻塞获取状态；锁被占用时返回最近一次缓存状态，而非误报错误
///
/// 并发安全设计：
/// - `lifecycle_lock` 串行化 start/stop 全流程（含 spawn 与早期退出检测等待），
///   避免并发 start 双 spawn、后启动者覆盖 process 槽位产生孤儿进程。
///   该锁可能被持有约 1.5s（早期退出检测），但 `get_status` 只依赖独立的
///   status 锁与 last_known_status 缓存，不会被 lifecycle_lock 阻塞。
/// - 所有共享字段使用 `tokio::sync::Mutex`，确保 guard 实现 Send，
///   可以安全跨 await 边界传递。
use crate::error::AppError;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::Child;
use tokio::sync::Mutex;
use tracing::{error, info, warn};

/// stderr 环形缓冲区容量上限（早期退出诊断时最多回看最近 200 行）
const STDERR_RING_CAP: usize = 200;

/// ClashAPI 就绪探测：TCP 连上并收到任意 HTTP 响应即就绪
///
/// 用于启动等待加速（成功路径原来固定睡满 1.5s）。裸 tokio TCP + 手写
/// HEAD/GET，200ms 内无响应按未就绪处理——探测本身不阻塞超过一轮轮询间隔。
/// 鉴权失败（401）也视为"就绪"：服务已在监听即启动成功，鉴权由调用方处理。
async fn is_clash_api_ready(port: u16) -> bool {
    use tokio::io::AsyncWriteExt;
    let timeout = tokio::time::Duration::from_millis(200);
    match tokio::time::timeout(timeout, async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        // 任意路径的 GET：只关心能否收到 HTTP 状态行，不解析 body
        let _ = stream.write_all(format!("GET /configs HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).await;
        let mut buf = [0u8; 16];
        stream.readable().await?;
        let _ = stream.try_read(&mut buf);
        Ok::<bool, std::io::Error>(buf.starts_with(b"HTTP"))
    })
    .await
    {
        Ok(Ok(ready)) => ready,
        _ => false,
    }
}

/// 等待端口不再被监听（孤儿内核清理后确认端口真正释放再拉起新内核）
#[allow(dead_code)]
async fn wait_port_released(port: u16, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !is_clash_api_ready(port).await {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

/// 清理命令行包含指定匹配串的游离 sing-box 进程（应用被强杀/重装后的孤儿）
///
/// # 背景（2026-10-16 实录）
///
/// 安装脚本用 `pkill -f`（SIGTERM）关闭旧应用——Tauri 不为此运行退出清理，
/// 已拉起的 sing-box 内核被孤儿化（PPID=1），继续占用 cache.db 文件锁与
/// ClashAPI/mixed 端口。新应用实例的 SidecarManager 没有它的句柄：
/// - `stop()` 对空槽位是空操作，孤儿无人可杀；
/// - `start()` 拉起的新内核因 cache.db 锁冲突 FATAL（sing-box 日志
///   `initialize cache-file: timeout`）；
/// - 而 `start()` 的「ClashAPI 就绪探测」连上的是**孤儿进程**的端口 →
///   误判启动成功 → 整个会话与一个不受控的陈旧内核对话：订阅切换"成功"
///   但不生效、守卫拿着陈旧节点反复故障转移、退出时又清不掉它。
///
/// # 判据
///
/// 按**命令行匹配串**匹配：主内核传自己的 config.json 全路径（精确），
/// 测试内核传 `<配置目录>/config_test_` 前缀（覆盖各端口段）。不按进程名
/// 滥杀——用户自行运行的其他 sing-box 实例不受影响。
/// 仅 Unix：Windows 服务模式的内核由 AuroDaemon 管理，本地模式 TUN 另有
/// 计划任务清理路径，均不走本函数的槽位模型。
#[cfg(unix)]
pub(crate) async fn reap_foreign_cores(cmd_match: &str, keep_pid: Option<u32>) -> usize {
    let out = match tokio::process::Command::new("pgrep")
        .args(["-f", "sing-box"])
        .output()
        .await
    {
        Ok(o) => o,
        Err(_) => return 0,
    };
    let self_pid = std::process::id();
    let mut reaped = 0usize;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(pid) = line.trim().parse::<u32>() else {
            continue;
        };
        if pid == self_pid || Some(pid) == keep_pid {
            continue;
        }
        // 本进程其他管理器的存活测试内核不是孤儿（探测面/吞吐测速互不误杀，
        // 2026-10-17 实录：测速 spawn 时把探测面常驻内核当孤儿清掉）
        if crate::core::test_core::is_live_managed_pid(pid) {
            continue;
        }
        // pgrep -f 只给 PID，用 ps 拿完整命令行确认匹配
        let cmd = match tokio::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
            .await
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
            Err(_) => continue,
        };
        if !cmd.contains(cmd_match) {
            continue;
        }
        warn!(
            "[sidecar] 发现引用同一配置的游离 sing-box 进程，执行清理: pid={} cmd={}",
            pid,
            cmd.trim()
        );
        // 先礼后兵：SIGTERM → 至多等 2s → SIGKILL
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .output()
            .await;
        let mut exited = false;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let alive = tokio::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !alive {
                exited = true;
                break;
            }
        }
        if !exited {
            let _ = tokio::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .output()
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        reaped += 1;
    }
    reaped
}

/// 内核日志文件持久化（logs/singbox.log 追加写，超限轮转为 .old）
///
/// 简单轮转策略：写入前检查大小，超过 2MB 时把当前文件 rename 为 .old
/// （旧 .old 被覆盖），轮转失败不阻断写主日志。
///
/// P1 修复（2026-09-27）：原先每行都 `fs::metadata` 查大小 + 重新
/// `OpenOptions::open` 写一行再关闭——即每条日志一次 open/write/close
/// 系统调用外加一次 stat。370 节点规模下 info 级日志实测达 1.7MB/13942 行，
/// 这条路径的开销可观。改为持有长生命周期 `File` 句柄：
/// - 句柄惰性打开并缓存，轮转发生时才重新打开
/// - 大小检查降频（每 256 行一次 stat），单行写入退化为单次 write
#[derive(Clone)]
struct KernelLogFile {
    path: PathBuf,
    inner: std::sync::Arc<std::sync::Mutex<KernelLogFileState>>,
}

struct KernelLogFileState {
    file: Option<std::fs::File>,
    /// 自上次轮转检查以来已写入的行数（用于 stat 降频）
    lines_since_check: u32,
}

impl KernelLogFile {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    /// 每写入 N 行才做一次 size stat（轮转精度下降但 I/O 大幅降低）
    const SIZE_CHECK_EVERY: u32 = 256;

    fn open() -> Self {
        let dir = crate::get_log_dir();
        let _ = std::fs::create_dir_all(&dir);
        Self {
            path: dir.join("singbox.log"),
            inner: std::sync::Arc::new(std::sync::Mutex::new(KernelLogFileState {
                file: None,
                lines_since_check: 0,
            })),
        }
    }

    fn append(&self, line: &str) {
        use std::io::Write;
        let mut state = match self.inner.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };

        // 首次写入或轮转后需要重新打开句柄
        if state.file.is_none() {
            if let Ok(f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                state.file = Some(f);
            }
        }

        // 降频的轮转检查
        state.lines_since_check += 1;
        if state.lines_since_check >= Self::SIZE_CHECK_EVERY {
            state.lines_since_check = 0;
            let needs_rotate = std::fs::metadata(&self.path)
                .map(|m| m.len() >= Self::MAX_BYTES)
                .unwrap_or(false);
            if needs_rotate {
                // 先丢弃句柄再轮转（Windows 上打开的文件无法 rename）
                state.file = None;
                let old = self.path.with_extension("log.old");
                let _ = std::fs::remove_file(&old);
                if std::fs::rename(&self.path, &old).is_err() {
                    // rename 失败（文件被占用等）：截断重来，保证日志不无限膨胀
                    let _ = std::fs::write(&self.path, "");
                }
                if let Ok(f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                {
                    state.file = Some(f);
                }
            }
        }

        if let Some(f) = state.file.as_mut() {
            let _ = writeln!(f, "{}", line);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SidecarStatus {
    Stopped,
    Starting,
    Running,
    Error(String),
}

/// 全部字段使用 tokio::sync::Mutex，确保 guard 实现 Send，可以安全跨 await 边界
pub struct SidecarManager {
    process: Arc<Mutex<Option<Child>>>,
    status: Arc<Mutex<SidecarStatus>>,
    /// 最近一次已知状态缓存：get_status 的 try_lock 失败时返回它，避免误报 Error
    last_known_status: Arc<Mutex<Option<SidecarStatus>>>,
    /// start/stop 串行锁：防止并发 start 双 spawn、并防止 stop 与 start 交错
    /// 产生孤儿进程。注意：此锁会被持有跨 await（最长约 1.5s 早期退出检测），
    /// 不能被 get_status 等查询路径依赖。
    lifecycle_lock: Arc<Mutex<()>>,
    /// 最近一次 start 使用的配置路径（崩溃自动重启复用）
    last_config_path: Arc<Mutex<Option<String>>>,
    /// 主动停止标记：stop_silent 置位、start 成功后清零。
    /// 崩溃监督器据此区分「用户主动停机」与「内核异常退出」——前者绝不重启。
    intentional_stop: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(target_os = "windows")]
    job: Option<crate::system::job::JobObject>,
}

/// 崩溃自动重启参数
impl SidecarManager {
    /// 连续崩溃自动重启的上限（**跨崩溃事件**计数，与 svc 侧 CoreManager 同型）
    ///
    /// 计数只在内核活过 `CRASH_STABLE_UPTIME_SECS` 后归零：每次拉起后几秒就再崩
    /// 的循环若按「单次事件」计数，会永远拿到满额的 3 次重试——每轮最长
    /// 1+4+16=21s 退避加抢端口，反复拉起本身就是故障源。用尽后放弃，
    /// 交由 proxy_guard 静默清理系统代理。
    const MAX_CONSECUTIVE_RESTARTS: u32 = 3;
    /// 单次崩溃事件内的退避重试次数（1s → 4s → 16s）
    const RESTART_BACKOFF_PER_EVENT: u32 = 3;
    /// 重启退避序列（秒）
    const RESTART_BACKOFF_SECS: [u64; 3] = [1, 4, 16];
    /// 连续重启计数的归零门槛（秒）：运行满该时长后崩溃视为独立事件
    const CRASH_STABLE_UPTIME_SECS: u64 = 300;
}

impl SidecarManager {
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        let job = crate::system::job::JobObject::create()
            .map_err(|e| error!("创建 Windows 作业对象失败: {}", e))
            .ok();

        Self {
            process: Arc::new(Mutex::new(None)),
            status: Arc::new(Mutex::new(SidecarStatus::Stopped)),
            last_known_status: Arc::new(Mutex::new(None)),
            lifecycle_lock: Arc::new(Mutex::new(())),
            last_config_path: Arc::new(Mutex::new(None)),
            intentional_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(target_os = "windows")]
            job,
        }
    }

    /// 更新状态并同时刷新最近已知状态缓存
    async fn set_status(&self, new_status: SidecarStatus) {
        *self.status.lock().await = new_status.clone();
        *self.last_known_status.lock().await = Some(new_status);
    }

    /// 非阻塞获取当前 sidecar 状态
    ///
    /// 使用 `try_lock` 而非 `lock().await`，避免在状态查询时阻塞调用方线程。
    /// 若锁被短暂占用（例如正在执行 start/stop 的状态变更），返回最近一次
    /// 已知状态缓存，而非误报 Error；缓存尚无数据时保守返回 Stopped。
    pub fn get_status(&self) -> SidecarStatus {
        match self.status.try_lock() {
            Ok(s) => s.clone(),
            Err(_) => match self.last_known_status.try_lock() {
                Ok(cached) => cached.clone().unwrap_or(SidecarStatus::Stopped),
                Err(_) => SidecarStatus::Stopped,
            },
        }
    }

    /// 仅更新状态为 Stopped，不实际终止进程
    pub async fn mark_stopped(&self) {
        self.set_status(SidecarStatus::Stopped).await;
    }

    /// 检查 macOS 下指定二进制文件是否已经配置 SUID root 权限
    #[cfg(target_os = "macos")]
    pub fn is_privileged_binary(path: &std::path::Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let is_root = meta.uid() == 0;
            let is_suid = (meta.mode() & 0o4000) != 0;
            is_root && is_suid
        } else {
            false
        }
    }

    /// 非 macOS 平台（Windows / Linux）无需 SUID root 权限标记，固定返回 false
    #[cfg(not(target_os = "macos"))]
    pub fn is_privileged_binary(_path: &std::path::Path) -> bool {
        false
    }

    /// 校验二进制路径是否包含 shell 特殊字符
    ///
    /// 提权命令通过 `osascript` 拼接 shell 字符串执行，路径会被嵌入单引号内。
    /// 路径由内部 `resolve_binary_path`（canonicalize 后的绝对路径）生成，
    /// 正常仅包含字母数字与常规文件名字符；一旦出现引号、反引号、`$`、
    /// 换行等 shell 元字符，即视为异常来源（注入风险），直接拒绝执行。
    #[cfg(target_os = "macos")]
    fn validate_binary_path_for_shell(path_str: &str) -> Result<(), AppError> {
        let forbidden = [
            '\'', '"', '$', '`', '\\', '\n', '\r', '\t', '\0', ';', '|', '&', '(',
            ')', '<', '>', '{', '}', '[', ']', '*', '?', '~', '!', '#',
        ];
        if path_str.chars().any(|c| forbidden.contains(&c)) {
            return Err(AppError::Permission(format!(
                "sing-box 二进制路径包含 shell 特殊字符，已拒绝执行提权命令: {}",
                path_str
            )));
        }
        Ok(())
    }

    /// 判断路径是否位于 macOS TCC 受保护目录（~/Documents、~/Desktop、~/Downloads）下
    ///
    /// TCC 对这三个目录的访问控制独立于传统 Unix 权限：即便提权后的 root 进程
    /// （osascript "with administrator privileges"）访问其中文件，也会被内核
    /// 按进程 TCC 标识拦截并返回 EPERM（Operation not permitted）。因此对位于
    /// 受保护目录内的二进制直接做 SUID 赋权必然失败，必须先复制到普通目录。
    /// `home` 参数注入便于单测；生产路径传当前用户 HOME。
    #[cfg(target_os = "macos")]
    fn is_tcc_protected_path_in(path: &std::path::Path, home: &std::path::Path) -> bool {
        let protected_components = ["Documents", "Desktop", "Downloads"];
        protected_components
            .iter()
            .any(|comp| path.starts_with(home.join(comp)))
    }

    /// 判断路径是否位于 macOS `.app` 应用包（`*.app/Contents/...`）内部
    ///
    /// `.app` 安装在 `/Applications` 下，随版本升级会被整包替换（旧的 SUID 权限会丢失或受代码签名约束）；
    /// 将内核暂存到用户数据根目录 `bin/` 再赋权，既避免改写应用包签名，也能统一交由 `core_paths` 管理升级与回收。
    #[cfg(target_os = "macos")]
    fn is_inside_app_bundle(path: &std::path::Path) -> bool {
        let comps: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        comps
            .windows(2)
            .any(|w| w[0].ends_with(".app") && w[1] == "contents")
    }

    /// 判断路径在赋 SUID 特权前是否必须先暂存复制到数据目录 `bin/`（TCC 受保护目录或 `.app` 应用包内）
    #[cfg(target_os = "macos")]
    fn needs_staging_for_privilege_in(path: &std::path::Path, home: &std::path::Path) -> bool {
        Self::is_tcc_protected_path_in(path, home) || Self::is_inside_app_bundle(path)
    }

    #[cfg(target_os = "macos")]
    fn needs_staging_for_privilege(path: &std::path::Path) -> bool {
        match std::env::var_os("HOME") {
            Some(home) => Self::needs_staging_for_privilege_in(path, std::path::Path::new(&home)),
            None => Self::is_inside_app_bundle(path),
        }
    }

    /// 将二进制复制到不受 TCC 与应用包只读约束的暂存目录 `bin/` 并返回新路径
    ///
    /// 复制策略：
    /// - 目标文件名统一采用 `core_paths::core_file_name("")`（即 `sing-box`），与在线升级保持一致；
    /// - 目标已存在且内容一致（大小一致且不早于源文件）时跳过复制，避免每次启动都重写 80MB 文件；
    /// - 复制采用"写临时文件 + rename"原子替换，并在落盘成功后清理 `sing-box-1.14.0` 等历史旧版本。
    #[cfg(target_os = "macos")]
    fn stage_binary_outside_tcc(path: &std::path::Path) -> Result<std::path::PathBuf, AppError> {
        Self::stage_binary_outside_tcc_in(path, &crate::get_data_root())
    }

    /// `stage_binary_outside_tcc` 的可测试核心：数据根目录由参数注入
    #[cfg(target_os = "macos")]
    fn stage_binary_outside_tcc_in(
        path: &std::path::Path,
        data_root: &std::path::Path,
    ) -> Result<std::path::PathBuf, AppError> {
        let file_name = crate::core_paths::core_file_name("");
        let bin_dir = data_root.join("bin");
        std::fs::create_dir_all(&bin_dir).map_err(|e| {
            AppError::Io(format!("创建内核暂存目录失败: {} ({})", bin_dir.display(), e))
        })?;
        let target = bin_dir.join(&file_name);

        // 内容一致则直接复用。fs::copy 不保留 mtime，拷贝后目标 mtime 必然
        // >= 源；源文件被替换为新版本（mtime 更新）后会触发重新拷贝。
        let mtime_of = |m: &std::fs::Metadata| {
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        };
        let same = match (
            std::fs::metadata(path),
            std::fs::metadata(&target),
        ) {
            (Ok(src), Ok(dst)) => {
                matches!((mtime_of(&src), mtime_of(&dst)), (Some(s), Some(d)) if s <= d)
                    && src.len() == dst.len()
            }
            _ => false,
        };
        if same {
            return Ok(target);
        }

        info!(
            "[sidecar] 将内核暂存复制到数据目录以允许提权与版本收敛: {:?} -> {:?}",
            path, target
        );
        let tmp_target = bin_dir.join(format!(".{}.tmp", file_name));
        std::fs::copy(path, &tmp_target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_target);
            AppError::Io(format!(
                "复制内核到暂存目录失败: {} ({})。请检查磁盘空间与目录权限",
                tmp_target.display(),
                e
            ))
        })?;
        if let Err(e) = std::fs::rename(&tmp_target, &target) {
            let _ = std::fs::remove_file(&tmp_target);
            return Err(AppError::Io(format!(
                "内核暂存副本替换失败: {} ({})",
                target.display(),
                e
            )));
        }
        // 确保普通用户可执行（fs::copy 会保留源权限，但目标目录可能是新建的）
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&target) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = std::fs::set_permissions(&target, perms);
            }
        }
        crate::core_paths::cleanup_stale_core_binaries(&bin_dir, &target);
        Ok(target)
    }

    /// 确保 macOS 下 sing-box 二进制文件具备 SUID root 特权（首次运行时请求一次管理员密码）
    #[cfg(target_os = "macos")]
    pub async fn ensure_privileged_binary(path: &std::path::Path) -> Result<(), AppError> {
        let abs_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let abs_path = std::fs::canonicalize(&abs_path).unwrap_or(abs_path);

        if Self::is_privileged_binary(&abs_path) {
            info!("[sidecar] sing-box 已具备 SUID root 权限，直接免密拉起: {:?}", abs_path);
            return Ok(());
        }

        info!("[sidecar] sing-box 未具备 SUID 权限，请求一次性管理员权限赋权: {:?}", abs_path);
        let binary_str = abs_path.to_string_lossy().to_string();

        // P0 安全：路径将被嵌入 osascript shell 命令，含特殊字符即拒绝执行
        Self::validate_binary_path_for_shell(&binary_str)?;

        let shell_cmd = format!(
            "chown root:admin '{}' && chmod +rx '{}' && chmod u+s '{}'",
            binary_str, binary_str, binary_str
        );
        let escaped_cmd = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let applescript = format!(
            "do shell script \"{}\" with administrator privileges",
            escaped_cmd
        );

        // 关键修复：osascript 子进程的 CWD 若位于 TCC 受保护目录（如 ~/Documents，
        // 开发环境从仓库目录启动时即是如此），提权后的 root shell 在初始化阶段
        // 就会因 getcwd() 被拒而报 shell-init 错误（cd 补丁无效——失败发生在
        // shell 执行任何命令之前）。显式切换到 /private/tmp 根治。
        let mut cmd = tokio::process::Command::new("osascript");
        cmd.arg("-e").arg(&applescript);
        cmd.current_dir("/private/tmp");

        let output = cmd
            .output()
            .await
            .map_err(|e| AppError::Sidecar(format!("执行 osascript 失败: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let err_msg = if stderr.contains("-128") || stderr.contains("User canceled") {
                "用户取消了管理员权限授权".to_string()
            } else {
                let mut msg = format!("特权赋权失败: {}", stderr.trim());
                if stderr.contains("Operation not permitted") {
                    msg.push_str(
                        "\n提示: 目标路径可能位于 macOS 隐私保护目录（~/Documents、~/Desktop、\
                         ~/Downloads，管理员权限也无法修改其中文件）或系统只读卷上。\
                         若从上述目录运行本应用，请在 系统设置 → 隐私与安全性 →\
                         完全磁盘访问权限 中为运行环境（终端/IDE）授权。",
                    );
                }
                msg
            };
            return Err(AppError::Sidecar(err_msg));
        }

        if Self::is_privileged_binary(&abs_path) {
            info!("[sidecar] sing-box SUID 赋权成功，后续启动 TUN 将永久免输密码");
            Ok(())
        } else {
            Err(AppError::Sidecar("特权赋权已执行但未能成功设置 SUID 标记".to_string()))
        }
    }

    /// 静默停止 sing-box 进程（不弹出 macOS 密码框）
    ///
    /// 用于应用退出场景：
    /// 直接通过子进程句柄 kill + wait 回收资源，确保退出后活动监视器零残留。
    /// wait 带 3 秒超时兜底：SUID root 进程可能拒绝非 root 父进程的 kill 信号
    /// （EPERM），此时 wait() 将永不返回，必须放弃等待避免退出流程无限挂起。
    pub async fn stop_silent(&self) -> Result<(), AppError> {
        // 与 start 串行：避免 stop 期间另一个 start 又拉起新进程
        let _lifecycle = self.lifecycle_lock.lock().await;
        // 先置主动停机标记再杀进程：崩溃监督器据此不把本次退出当崩溃重启
        self.intentional_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let child = self.process.lock().await.take();

        if let Some(mut child) = child {
            if let Err(e) = child.kill().await {
                // 不再静默吞掉失败（如 SUID root 进程返回 EPERM），必须留痕
                error!("[sidecar] 向 sing-box 子进程发送 kill 信号失败: {}", e);
            }
            match tokio::time::timeout(
                std::time::Duration::from_secs(3),
                child.wait(),
            )
            .await
            {
                Ok(_) => {
                    info!("[sidecar] sing-box 子进程已停止并回收");
                }
                Err(_) => {
                    error!(
                        "[sidecar] sing-box 子进程 3 秒内未退出（root 进程可能拒绝了终止信号），\
                         进程已残留，需手动清理"
                    );
                }
            }
        }

        // 清理旧版本可能残留的 PID 文件
        #[cfg(target_os = "macos")]
        {
            let pid_file = std::env::temp_dir().join("auroweave-singbox.pid");
            let _ = std::fs::remove_file(&pid_file);
        }

        // 兜底清理游离内核：本实例可能从未持有过句柄（例如前一个实例被强杀，
        // 内核孤儿化后由本实例重启——此时 stop 的空操作杀不掉它），退出时
        // 按上次使用的配置路径补刀，避免把孤儿留给下一个实例/用户。
        #[cfg(unix)]
        {
            let cfg_path = self.last_config_path.lock().await.clone();
            if let Some(cfg_path) = cfg_path {
                let reaped = reap_foreign_cores(&cfg_path, None).await;
                if reaped > 0 {
                    info!("[sidecar] 停机时额外清理了 {} 个游离 sing-box 进程", reaped);
                }
            }
        }

        self.set_status(SidecarStatus::Stopped).await;
        Ok(())
    }

    /// 启动 sing-box 子进程
    ///
    /// 完整启动流程：
    /// 1. 状态守卫：若已在运行/启动中则幂等返回，否则标记为 Starting
    /// 2. 生命周期串行锁：确保同一时刻只有一个 start/stop 在执行，
    ///    并发 start 不会双 spawn、不会覆盖 process 槽位产生孤儿进程
    /// 3. 定位二进制：通过 `resolve_binary_path` 多路径搜索
    /// 4. 特权检测（macOS）：若配置包含 TUN 入站，确保具备 SUID 权限（首次请求一次，之后永久免密）
    /// 5. 拉起进程：`tokio::process::Command` 启动子进程，管道捕获 stdout/stderr
    /// 6. 日志转发：spawn 异步任务将 stdout/stderr 逐行写入 tracing 日志
    /// 7. 早期退出检测：每 100ms 轮询 `try_wait()`，上限 15 次（总 1.5s，可提前退出）
    /// 8. Job Object 绑定（Windows）：确保子进程随主进程退出
    /// 9. 状态更新：标记为 Running
    pub async fn start(&self, config_path: &str) -> Result<(), AppError> {
        // ---- 阶段1: 状态守卫（快速路径），避免重复启动 ----
        // 若另一个 start 正在进行（Starting），直接幂等返回，不与它竞争
        {
            let status = self.status.lock().await;
            match *status {
                SidecarStatus::Running => {
                    info!("sing-box 已在运行，跳过启动");
                    return Ok(());
                }
                SidecarStatus::Starting => {
                    info!("sing-box 正在启动中，跳过重复启动");
                    return Ok(());
                }
                _ => {}
            }
        }

        // ---- 阶段1b: 生命周期串行锁 ----
        // 该锁会跨 spawn 与早期退出检测（最长约 1.5s）持有；
        // get_status 不依赖此锁，因此不会阻塞状态查询。
        // 若等待期间另一个 start 已完成，锁内二次检查会幂等返回。
        let _lifecycle = self.lifecycle_lock.lock().await;
        {
            let status = self.status.lock().await;
            match *status {
                SidecarStatus::Running | SidecarStatus::Starting => {
                    info!("sing-box 已由并发请求启动，跳过本次启动");
                    return Ok(());
                }
                _ => {}
            }
        }
        self.set_status(SidecarStatus::Starting).await;
        // 新一轮启动 = 非主动停机状态（崩溃监督器的重启入口同样经过这里清零）
        self.intentional_stop
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *self.last_config_path.lock().await = Some(config_path.to_string());

        // ---- 阶段2: 定位 sing-box 可执行文件 ----
        let binary_path = Self::resolve_binary_path()?;
        info!("找到 sing-box 执行文件: {:?}", binary_path);

        // ---- 阶段2a: 清理引用同一配置的游离内核（孤儿） ----
        // 应用被强杀（安装脚本 pkill / 系统杀进程）后，旧内核孤儿化并继续
        // 占用 cache.db 锁与 ClashAPI 端口。不清理则新内核必然 FATAL，且
        // 下方「就绪探测」会命中孤儿的端口误判启动成功——整个会话与一个
        // 不受控的陈旧内核对话（订阅切换不生效、守卫反复故障转移）。
        #[cfg(unix)]
        {
            let keep_pid = {
                let guard = self.process.lock().await;
                guard.as_ref().and_then(|c| c.id())
            };
            let reaped = reap_foreign_cores(config_path, keep_pid).await;
            if reaped > 0 {
                info!(
                    "[sidecar] 已清理 {} 个游离 sing-box 进程，等待端口释放",
                    reaped
                );
                let clash_port = crate::core::clash_api::get_clash_api_port();
                if !wait_port_released(clash_port, std::time::Duration::from_millis(2000)).await {
                    warn!("[sidecar] 端口 {} 在孤儿清理后仍被占用，仍尝试拉起", clash_port);
                }
            }
        }

        // ---- 阶段2b: macOS TUN 模式 SUID 特权保障 ----
        // 二进制若位于 TCC 受保护目录（开发环境仓库在 ~/Documents 下、或用户
        // 从 ~/Downloads 直接运行应用），root 也无法对其 chown/chmod，必须先
        // 复制到数据目录的 bin/ 再对副本赋权与拉起
        #[cfg(target_os = "macos")]
        let mut binary_path = binary_path;
        #[cfg(target_os = "macos")]
        {
            let is_tun = std::fs::read_to_string(config_path)
                .map(|c| c.contains("\"type\": \"tun\"") || c.contains("\"type\":\"tun\""))
                .unwrap_or(false);
            if is_tun {
                if Self::needs_staging_for_privilege(&binary_path) {
                    binary_path = Self::stage_binary_outside_tcc(&binary_path)?;
                }
                if let Err(e) = Self::ensure_privileged_binary(&binary_path).await {
                    self.set_status(SidecarStatus::Stopped).await;
                    return Err(e);
                }
            }
        }

        info!("启动 sing-box: {:?} run -c {}", binary_path, config_path);

        // ---- 阶段3: 拉起子进程，管道捕获 stdout/stderr ----
        use std::process::Stdio;
        let mut cmd = tokio::process::Command::new(&binary_path);
        cmd.arg("--disable-color")
            .arg("run")
            .arg("-c")
            .arg(config_path)
            .env("ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::system::process::hide_window_tokio(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| {
                let err_msg = format!("拉起 sing-box 失败: {}", e);
                error!("{}", err_msg);
                AppError::Sidecar(err_msg)
            })?;

        // ---- 阶段4: 日志转发 ----
        // stderr 使用固定容量环形缓冲（VecDeque，上限 200 行），
        // 避免异常进程狂刷日志导致内存无上限增长
        let stdout = child.stdout.take();
        let stderr_lines_arc = Arc::new(Mutex::new(VecDeque::<String>::new()));
        // 内核日志文件持久化：追加写入 logs/singbox.log，超过 2MB 轮转为 .old
        // （日志页 WS 流是内存态刷新即丢，落盘后崩溃/拒载问题可事后排查）
        let kernel_log = KernelLogFile::open();
        if let Some(stderr) = child.stderr.take() {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let arc_clone = stderr_lines_arc.clone();
            let log_file = kernel_log.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    error!("[sing-box error] {}", line);
                    log_file.append(&format!("[ERR] {}", line));
                    let mut buf = arc_clone.lock().await;
                    if buf.len() >= STDERR_RING_CAP {
                        buf.pop_front();
                    }
                    buf.push_back(line);
                }
            });
        }

        if let Some(stdout) = stdout {
            let log_file = kernel_log.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    info!("[sing-box] {}", line);
                    log_file.append(&format!("[INF] {}", line));
                }
            });
        }

        // ---- 阶段5: 早期退出检测 + 就绪加速 ----
        // 语义：1.5s 内进程死亡才算启动失败；成功路径原来必须睡满 1.5s。
        // 优化：每 100ms 轮询时顺带探测 ClashAPI 是否就绪（GET /configs），
        // 就绪即认为启动成功并提前返回（sing-box 实际 exec→监听通常 <300ms），
        // 拉起耗时从固定 1.5s 压缩到 ~200-400ms；未就绪继续轮询，保底
        // 语义（1.5s 死亡窗口）完全不变。
        let clash_port = crate::core::clash_api::get_clash_api_port();
        let mut early_exit: Option<std::process::ExitStatus> = None;
        for _ in 0..15 {
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            match child.try_wait() {
                Ok(Some(exit_status)) => {
                    early_exit = Some(exit_status);
                    break;
                }
                Ok(None) => {
                    // ClashAPI 就绪探测：成功即提前完成启动（无 HTTP 客户端池
                    // 依赖——裸 tokio TCP + 手写 GET，避免在 sidecar 模块引入 reqwest）
                    if is_clash_api_ready(clash_port).await {
                        info!("[sidecar] ClashAPI 已就绪，提前完成启动等待");
                        break;
                    }
                }
                Err(e) => {
                    warn!("检查 sing-box 进程状态时出现警告: {}", e);
                }
            }
        }

        if let Some(exit_status) = early_exit {
            let mut err_msg = format!(
                "sing-box 启动后立即退出，退出码: {:?}",
                exit_status.code()
            );
            let lines = stderr_lines_arc.lock().await;
            if !lines.is_empty() {
                err_msg = format!("{}\n详情: {}", err_msg, lines.iter().rev().take(30).rev().cloned().collect::<Vec<String>>().join("\n"));
            }
            drop(lines);
            self.set_status(SidecarStatus::Stopped).await;
            return Err(AppError::Sidecar(err_msg));
        }

        // ---- 阶段6: 存储子进程句柄 + Job Object 绑定 ----
        {
            let mut proc_guard = self.process.lock().await;
            // 防御性回收：正常流程 stop 已清空槽位，若此处仍有残留句柄
            // （历史异常路径遗留），先 kill 回收，避免覆盖槽位产生孤儿进程
            if let Some(mut stale) = proc_guard.take() {
                warn!("[sidecar] process 槽位存在残留句柄，启动前先回收旧进程");
                let _ = stale.kill().await;
                let _ = stale.wait().await;
            }
            *proc_guard = Some(child);

            #[cfg(target_os = "windows")]
            {
                if let Some(ref j) = self.job {
                    if let Some(ref p) = *proc_guard {
                        if let Some(handle) = p.raw_handle() {
                            let _ = j.assign_process(handle);
                        }
                    }
                }
            }
        }

        // ---- 阶段6b: 进程退出监听 + 崩溃自动重启 ----
        // 历史缺陷：Running 状态置位后无人监控子进程，内核崩溃/被系统杀死时
        // get_status 仍返回 Running，自愈体系（core_query_running 等）整体静默失效。
        // 此处以低频轮询 try_wait 检测退出。检测到**非主动停机**的退出时，先按
        // 1s/4s/16s 有限次退避把内核拉回来——旧实现只把状态回落 Stopped，
        // 用户从「断网」变成「无声无息失去代理」，30s 后 proxy_guard 再把
        // 系统代理关掉，全程无提示。跨崩溃事件的额度用尽（连续 3 次拉起后
        // 都没活满 300s）才放弃，交由 proxy_guard 兜底收敛。
        {
            let process = self.process.clone();
            let status = self.status.clone();
            let last_known = self.last_known_status.clone();
            let lifecycle = self.lifecycle_lock.clone();
            let intentional = self.intentional_stop.clone();
            let last_config_path = self.last_config_path.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_millis(800));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // 跨崩溃事件的重启额度，与「本次内核开始运行的时刻」配对使用
                let mut restarts_used: u32 = 0;
                let mut up_since = tokio::time::Instant::now();
                loop {
                    interval.tick().await;
                    let exited = {
                        let mut guard = process.lock().await;
                        match guard.as_mut() {
                            Some(child) => matches!(child.try_wait(), Ok(Some(_))),
                            // 槽位被 stop() 清空：正常停机，结束监听
                            None => return,
                        }
                    };
                    if exited {
                        let cur = status.lock().await.clone();
                        if !matches!(cur, SidecarStatus::Running) {
                            return; // stop() 已正常处理，避免重复干预
                        }
                        // last_known 缓存同步，避免 get_status 读到陈旧 Running
                        *status.lock().await = SidecarStatus::Stopped;
                        *last_known.lock().await = Some(SidecarStatus::Stopped);

                        if intentional.load(std::sync::atomic::Ordering::SeqCst) {
                            return; // 主动停机，绝不重启
                        }

                        // 内核活过门槛时长后崩溃视为独立事件，重启额度复位；
                        // 否则「拉起→几秒再崩」的循环每轮都能拿满退避重试次数
                        if up_since.elapsed()
                            >= std::time::Duration::from_secs(Self::CRASH_STABLE_UPTIME_SECS)
                        {
                            restarts_used = 0;
                        }
                        if restarts_used >= Self::MAX_CONSECUTIVE_RESTARTS {
                            error!(
                                "[sidecar] sing-box 连续 {} 次自动重启后仍未稳定运行（<{}s），\
                                 放弃自愈；系统代理将由守护进程静默收敛",
                                Self::MAX_CONSECUTIVE_RESTARTS,
                                Self::CRASH_STABLE_UPTIME_SECS
                            );
                            return;
                        }
                        restarts_used += 1;

                        // 崩溃自动重启：本次事件内按 1s/4s/16s 有限次退避
                        for attempt in 1..=Self::RESTART_BACKOFF_PER_EVENT {
                            let delay = Self::RESTART_BACKOFF_SECS
                                [((attempt - 1) as usize).min(Self::RESTART_BACKOFF_SECS.len() - 1)];
                            warn!(
                                "[sidecar] 检测到 sing-box 异常退出，{}s 后自动重启（\
                                 本事件第 {}/{} 次，累计第 {}/{} 次）",
                                delay,
                                attempt,
                                Self::RESTART_BACKOFF_PER_EVENT,
                                restarts_used,
                                Self::MAX_CONSECUTIVE_RESTARTS
                            );
                            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                            // 退避窗口内用户可能已主动 start/stop：以当前状态为准
                            if intentional.load(std::sync::atomic::Ordering::SeqCst) {
                                return;
                            }
                            let status_snapshot = status.try_lock().ok().map(|g| g.clone());
                            if status_snapshot != Some(SidecarStatus::Stopped) {
                                return;
                            }
                            let Some(cfg) = last_config_path.lock().await.clone() else {
                                return;
                            };
                            // 串行化重启：与并发 start/stop 互斥
                            let _lifecycle = lifecycle.lock().await;
                            // 取锁前查过一次，但 `stop_silent` 正是**持 lifecycle 锁**
                            // 置 intentional_stop 的：拿锁后必须复查，否则退避窗口内
                            // 的主动停机会被本监督器复活（旧实现只比对了 status，
                            // 而主动停机后的 status 同样是 Stopped，区分不了两种来源）
                            if intentional.load(std::sync::atomic::Ordering::SeqCst) {
                                return;
                            }
                            let status_snapshot = status.try_lock().ok().map(|g| g.clone());
                            if status_snapshot != Some(SidecarStatus::Stopped) {
                                return;
                            }
                            *status.lock().await = SidecarStatus::Starting;
                            // 重启不经过 start()（会再 spawn 一个监听任务）：
                            // 复用本任务直接拉起新进程并继续监听新句柄
                            match Self::spawn_core_child(&cfg).await {
                                Ok(new_child) => {
                                    *process.lock().await = Some(new_child);
                                    *status.lock().await = SidecarStatus::Running;
                                    *last_known.lock().await = Some(SidecarStatus::Running);
                                    warn!(
                                        "[sidecar] sing-box 已自动重启（本事件第 {} 次尝试成功）",
                                        attempt
                                    );
                                    // 新的运行起点：稳定运行满门槛后额度复位
                                    up_since = tokio::time::Instant::now();
                                    break; // 回到监听循环，继续监控新进程
                                }
                                Err(e) => {
                                    error!("[sidecar] 自动重启失败（本事件第 {}/{} 次）: {}",
                                        attempt, Self::RESTART_BACKOFF_PER_EVENT, e);
                                    *status.lock().await = SidecarStatus::Stopped;
                                    *last_known.lock().await = Some(SidecarStatus::Stopped);
                                }
                            }
                            if attempt == Self::RESTART_BACKOFF_PER_EVENT {
                                error!(
                                    "[sidecar] sing-box 本次崩溃事件退避重试 {} 次仍拉不起，\
                                     放弃自动重启；系统代理将由守护进程静默收敛",
                                    Self::RESTART_BACKOFF_PER_EVENT
                                );
                                return;
                            }
                        }
                        continue;
                    }
                    let running = matches!(*status.lock().await, SidecarStatus::Running);
                    if !running {
                        return; // stop() 已正常处理，避免重复干预
                    }
                }
            });
        }

        // ---- 阶段7: 标记为 Running，启动完成 ----
        self.set_status(SidecarStatus::Running).await;
        info!("sing-box 子进程启动成功");
        Ok(())
    }

    /// 仅拉起内核子进程（崩溃自动重启专用：不含状态守卫与监听任务 spawn）
    ///
    /// 与 `start` 的阶段 2-6 相同的定位二进制 → SUID 保障 → spawn → 日志转发 →
    /// 早期退出检测 → 槽位存储流程；状态管理由调用方（监听任务）负责。
    async fn spawn_core_child(config_path: &str) -> Result<Child, AppError> {
        let binary_path = Self::resolve_binary_path()?;

        #[cfg(target_os = "macos")]
        let mut binary_path = binary_path;
        #[cfg(target_os = "macos")]
        {
            let is_tun = std::fs::read_to_string(config_path)
                .map(|c| c.contains("\"type\": \"tun\"") || c.contains("\"type\":\"tun\""))
                .unwrap_or(false);
            if is_tun {
                if Self::needs_staging_for_privilege(&binary_path) {
                    binary_path = Self::stage_binary_outside_tcc(&binary_path)?;
                }
                // 重启路径静默尝试 SUID：已赋权则免密通过，未赋权则失败放弃
                //（绝不在此弹密码框——用户不在场的崩溃重启不能阻塞 UI）
                if !Self::is_privileged_binary(&binary_path) {
                    return Err(AppError::Sidecar(
                        "sing-box 未具备 SUID 权限，TUN 模式无法静默自动重启".to_string(),
                    ));
                }
            }
        }

        use std::process::Stdio;
        let mut cmd = tokio::process::Command::new(&binary_path);
        cmd.arg("--disable-color")
            .arg("run")
            .arg("-c")
            .arg(config_path)
            .env("ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        crate::system::process::hide_window_tokio(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| AppError::Sidecar(format!("拉起 sing-box 失败: {}", e)))?;

        // 日志转发（与 start 一致：stderr 环形缓冲 + 内核日志文件）
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let kernel_log = KernelLogFile::open();
        if let Some(stderr) = stderr {
            let log_file = kernel_log.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    error!("[sing-box error] {}", line);
                    log_file.append(&format!("[ERR] {}", line));
                }
            });
        }
        if let Some(stdout) = stdout {
            let log_file = kernel_log.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    info!("[sing-box] {}", line);
                    log_file.append(&format!("[INF] {}", line));
                }
            });
        }

        // 早期退出检测：spawn 后短暂窗口内死亡视为重启失败（配置错/端口冲突）
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            match child.try_wait() {
                Ok(Some(exit_status)) => {
                    return Err(AppError::Sidecar(format!(
                        "sing-box 重启后立即退出，退出码: {:?}",
                        exit_status.code()
                    )));
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("检查 sing-box 进程状态时出现警告: {}", e);
                }
            }
        }
        Ok(child)
    }

    /// 兼容接口：通过 SUID 启动 sing-box（macOS TUN 模式直接调用 start）
    #[cfg(target_os = "macos")]
    pub async fn start_privileged(&self, config_path: &str) -> Result<(), AppError> {
        self.start(config_path).await
    }

    /// 兼容接口：重启 sing-box
    #[cfg(target_os = "macos")]
    pub async fn restart_privileged(&self, config_path: &str) -> Result<(), AppError> {
        self.stop().await?;
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
        self.start(config_path).await
    }

    /// 停止 sing-box 子进程并回收资源
    pub async fn stop(&self) -> Result<(), AppError> {
        self.stop_silent().await
    }

    /// 系统从睡眠/休眠唤醒后重启 sing-box
    ///
    /// 唤醒后网络栈可能处于异常状态（TUN 网卡失联、DNS 缓存过期等），
    /// 需要先停止再重新启动 sing-box 以恢复正常代理。
    /// 中间留 500ms 间隔确保旧进程完全释放端口和资源。
    pub async fn handle_wake(&self, config_path: &str) -> Result<(), AppError> {
        warn!("系统从睡眠唤醒，重启 sing-box...");
        self.stop().await?;
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        self.start(config_path).await
    }

    /// 多路径候选自动匹配 sing-box 二进制文件路径
    ///
    /// 搜索策略（按候选目录顺序遍历，选择修改时间最新的匹配文件）：
    /// 1. 开发环境相对路径：`src-tauri/sidecar-bin/<platform>`
    /// 2. 打包后相对路径：`sidecar-bin/<platform>`
    /// 3. 可执行文件同目录（安装后的标准位置）
    /// 4. `%ProgramData%\Auroweave\bin`（服务安装后的位置）
    ///
    /// 在每个候选目录中查找 `sing-box*` 前缀的可执行文件，
    /// 按文件修改时间选择最新版本（支持多版本共存场景）。
    pub fn resolve_binary_path() -> Result<PathBuf, AppError> {
        // 路径决策已收敛到 core_paths（唯一真源）。
        // 这里保留 Result 包装仅为兼容既有调用方签名，避免全量改动的噪音。
        crate::core_paths::resolve_core_binary()
            .ok_or_else(|| AppError::Sidecar("未找到 sing-box 内核二进制".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_privileged_binary_non_existent() {
        let fake_path = std::path::Path::new("/non/existent/path");
        #[cfg(target_os = "macos")]
        assert!(!SidecarManager::is_privileged_binary(fake_path));
    }

    /// shell 特殊字符路径必须被提权命令拒绝（注入防护）
    #[cfg(target_os = "macos")]
    #[test]
    fn test_validate_binary_path_rejects_special_chars() {
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/sing-box").is_ok());
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/si'ng-box").is_err());
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/sing\"box").is_err());
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/sing-$box").is_err());
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/sing`box").is_err());
        assert!(SidecarManager::validate_binary_path_for_shell("/tmp/sing\nbox").is_err());
    }

    /// TCC 受保护目录检测：~/Documents、~/Desktop、~/Downloads 内为 true，
    /// 同名前缀目录（如 ~/Documents-backup）不误伤
    #[cfg(target_os = "macos")]
    #[test]
    fn test_is_tcc_protected_path() {
        let home = std::path::Path::new("/Users/tester");
        assert!(SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/Users/tester/Documents/Git/app/bin/sing-box"),
            home
        ));
        assert!(SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/Users/tester/Downloads/sing-box"),
            home
        ));
        assert!(SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/Users/tester/Desktop/app"),
            home
        ));
        // 同名前缀目录不算受保护（starts_with 是路径组件语义）
        assert!(!SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/Users/tester/Documents-backup/sing-box"),
            home
        ));
        // 数据目录不受保护
        assert!(!SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/Users/tester/Library/Application Support/Auroweave/bin/sing-box"),
            home
        ));
        // 系统路径不受保护
        assert!(!SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/usr/local/bin/sing-box"),
            home
        ));
        assert!(!SidecarManager::is_tcc_protected_path_in(
            &std::path::Path::new("/private/tmp/sing-box"),
            home
        ));
    }

    /// 暂存复制：目标统一命名为 `bin/sing-box`、自动回收历史旧版本内核、内容一致时跳过复制、
    /// 源更新后重新复制，并正确识别 `.app` 应用包路径需要暂存
    #[cfg(target_os = "macos")]
    #[test]
    fn test_stage_binary_outside_tcc() {
        let tmp = std::env::temp_dir().join(format!(
            "auroweave-tcc-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("创建测试目录失败");

        // .app 应用包内的内核必须被识别为需要暂存复制到 bin/，避免直接修改应用包权限破坏签名
        let home = std::path::Path::new("/Users/tester");
        assert!(SidecarManager::needs_staging_for_privilege_in(
            std::path::Path::new(
                "/Applications/Auroweave.app/Contents/Resources/sidecar-bin/macos-arm64/sing-box"
            ),
            home
        ));
        assert!(!SidecarManager::needs_staging_for_privilege_in(
            std::path::Path::new("/Users/tester/Library/Application Support/Auroweave/bin/sing-box"),
            home
        ));

        // 数据根目录注入为临时目录，避免污染真实 ~/Library 数据目录
        let data_root = tmp.join("data-root");
        let bin_dir = bin_dir_of(&data_root);
        std::fs::create_dir_all(&bin_dir).expect("创建 bin 目录失败");
        // 预先放置历史带版本号残留，验证暂存新版后自动清理
        let legacy_bin = bin_dir.join("sing-box-1.14.0");
        std::fs::write(&legacy_bin, b"old-1.14.0").expect("写历史旧核失败");

        let src = tmp.join("sing-box-bundled");
        std::fs::write(&src, b"v1").expect("写源文件失败");

        let staged = SidecarManager::stage_binary_outside_tcc_in(&src, &data_root)
            .expect("暂存失败");
        assert_eq!(staged, bin_dir.join("sing-box"));
        assert_eq!(std::fs::read(&staged).unwrap(), b"v1");
        // 历史版本应被自动回收，半成品临时文件不残留
        assert!(!legacy_bin.exists(), "历史旧内核 sing-box-1.14.0 应被自动回收");
        assert!(!bin_dir.join(".sing-box.tmp").exists());

        // 副本 mtime 必然 >= 源（fs::copy 不保留源 mtime）→ 跳过复制复用副本
        let staged2 = SidecarManager::stage_binary_outside_tcc_in(&src, &data_root)
            .expect("第二次暂存失败");
        assert_eq!(staged2, staged);

        // 源更新（mtime 变新）→ 重新复制
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&src, b"v2-longer").expect("更新源文件失败");
        let staged3 = SidecarManager::stage_binary_outside_tcc_in(&src, &data_root)
            .expect("第三次暂存失败");
        assert_eq!(staged3, staged);
        assert_eq!(std::fs::read(&staged3).unwrap(), b"v2-longer");
        assert!(!bin_dir.join(".sing-box.tmp").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(target_os = "macos")]
    fn bin_dir_of(data_root: &std::path::Path) -> std::path::PathBuf {
        data_root.join("bin")
    }
}

impl Default for SidecarManager {
    fn default() -> Self {
        Self::new()
    }
}
