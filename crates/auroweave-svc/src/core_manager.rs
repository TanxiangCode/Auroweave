/// sing-box 子进程管理（服务端侧）
/// 作者: TanXiang
///
/// CoreManager 运行在 AuroDaemon 系统服务/计划任务进程内，负责 sing-box 子进程的
/// 完整生命周期管理。与前端侧的 `SidecarManager` 不同，此处运行在提权环境（SYSTEM 或
/// 管理员权限），可创建 TUN 虚拟网卡等需要特权的 inbound。
///
/// - **启动流程** (`start`):
///   1. 生命周期串行锁（与前端侧 SidecarManager 的 lifecycle_lock 同型）：
///      防止并发 RELOAD_CONFIG 双 spawn、pid 槽位被后者覆盖导致前一个进程
///      脱管成孤儿、GET_STATUS 从此说谎
///   2. 状态守卫：Running 先停止再重启；Starting 视为并发调用直接拒绝
///   3. 定位 sing-box 二进制（多路径候选 + 按修改时间选最新）
///   4. 将配置内容写入缓存文件 `%ProgramData%\Auroweave\config\config.json`
///   5. 使用 `tokio::process::Command` 拉起子进程，Windows 上隐藏窗口
///   6. Windows Job Object 绑定：确保 AuroDaemon 退出时 sing-box 自动终止
///   7. 日志转发：spawn 异步任务将 stdout/stderr 写入 tracing 日志
///   8. 早期退出检测（锁外）：等待 1.5 秒后 try_wait，结果存局部变量
///   9. 短暂重新取锁提交最终状态（Running / Stopped / Error）
///   10. 进程退出监听：spawn 后台任务监听 child.wait()，进程退出后自动更新状态
///
/// - **停止流程** (`stop`):
///   1. 置主动停机标记（崩溃监督器据此不重启）
///   2. 取出 PID（take 后 pid 字段为 None）
///   3. 在 kill 前比对进程启动时间，防止 PID 被复用后误杀无关进程
///   4. 通过 `tokio::task::spawn_blocking` 执行 `taskkill /F /PID` 强制终止
///      （外部进程创建阻塞时长可控，通常 < 100ms，不占用异步 worker 线程）
///   5. 等待 500ms 确保进程释放资源
///   6. 更新状态为 Stopped
///
/// - **崩溃自愈** (`spawn_crash_supervisor`):
///   服务进程内常驻监督任务：观测 Running→Stopped 的**非主动**迁移即按
///   有限次指数退避（1s/4s/16s）重启内核，复用最近一次成功启动的配置内容。
///   旧实现崩溃后只清理状态——服务模式下没有 GUI 守护兜底，内核崩溃等于
///   代理静默失效直到用户手动干预。
///
/// 线程安全：pid 和 status 均使用 `tokio::sync::Mutex`，可安全跨 await 边界传递。
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

use tracing::{error, info, warn};

#[derive(Debug, Clone, PartialEq)]
pub enum CoreStatus {
    Stopped,
    Starting,
    Running,
    Error(String),
}

pub struct CoreManager {
    pid: Arc<Mutex<Option<u32>>>,
    status: Arc<Mutex<CoreStatus>>,
    /// sing-box 拉起时记录的进程启动时间（Windows FILETIME u64），
    /// 用于 stop 时防 PID 复用：若 PID 对应进程的当前启动时间与记录不符，
    /// 说明原进程已退出、PID 被系统复用到无关进程，拒绝 taskkill。
    started_at: Arc<Mutex<Option<u64>>>,
    /// 生命周期串行锁：串行化 start/stop 全流程（含 1.5s 早期退出检测）。
    /// 与 GUI 侧 SidecarManager::lifecycle_lock 同型——服务端此前没有对应物，
    /// 并发 RELOAD_CONFIG 会双 spawn：后启动者覆盖 pid 槽位，前者脱管成孤儿，
    /// 且后者的内核因端口冲突退出后把状态置为 Stopped，而实际内核在跑。
    lifecycle_lock: Arc<Mutex<()>>,
    /// 最近一次成功启动使用的配置内容（崩溃自愈重启复用）
    last_config: Arc<Mutex<Option<String>>>,
    /// 主动停机标记：stop() 置位、start() 成功后清零
    intentional_stop: Arc<std::sync::atomic::AtomicBool>,
}

/// 崩溃自愈参数
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl CoreManager {
    /// 最大连续重启次数（超过后放弃，等待 IPC 下发新配置时恢复）
    pub const MAX_CONSECUTIVE_RESTARTS: u32 = 3;
    /// 运行稳定多久后重置连续崩溃计数
    pub const STABLE_RUNTIME_SECS: u64 = 300;
    /// 重启退避序列（秒）
    pub const RESTART_BACKOFF_SECS: [u64; 3] = [1, 4, 16];
}

impl CoreManager {
    pub fn new() -> Self {
        Self {
            pid: Arc::new(Mutex::new(None)),
            status: Arc::new(Mutex::new(CoreStatus::Stopped)),
            started_at: Arc::new(Mutex::new(None)),
            lifecycle_lock: Arc::new(Mutex::new(())),
            last_config: Arc::new(Mutex::new(None)),
            intentional_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 查询内核当前状态和 PID
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub async fn get_status(&self) -> (CoreStatus, Option<u32>) {
        let status = self.status.lock().await.clone();
        let pid = *self.pid.lock().await;
        (status, pid)
    }

    /// 启动（或重启）sing-box 子进程
    ///
    /// 完整启动流程：
    /// 1. 状态守卫：Running/Starting 时先停止再重启（Starting 视为并发调用，拒绝）
    /// 2. 短暂持锁将状态置为 Starting 后立即释放（锁不跨 1.5s 早期退出检测等待）
    /// 3. 定位 sing-box 二进制路径
    /// 4. 将配置内容写入缓存文件
    /// 5. 拉起子进程（Windows 隐藏窗口）
    /// 6. Windows Job Object 绑定（进程级联终止）
    /// 7. 日志转发（stdout/stderr → tracing）
    /// 8. 早期退出检测（1.5 秒 try_wait，锁外进行；结果保存在局部变量）
    /// 9. 结束时短暂重新获取锁提交最终状态（Running / Stopped / Error）
    /// 10. 后台监听进程退出
    ///
    /// 锁策略说明：早期退出检测需等待 1.5 秒，若整个流程持锁，
    /// 并发的 get_status / stop 调用会被阻塞整整 1.5 秒（原实现即如此）。
    /// 现改为：置 Starting 后立即释放锁，检测与拉起过程全部在锁外进行，
    /// 仅在提交最终状态时短暂重新获取。
    pub async fn start(&self, config_content: &str) -> Result<(), String> {
        // 生命周期串行：整个 start（含 stop+restart 与 1.5s 早期退出检测）持有，
        // 并发 RELOAD_CONFIG 在此排队而非交错执行
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.start_locked(config_content).await
    }

    /// start 的锁内实现（调用方必须已持有 lifecycle_lock）
    async fn start_locked(&self, config_content: &str) -> Result<(), String> {
        let endpoint = core_readiness::Endpoint::parse(config_content.as_bytes())?;
        let binary_path = Self::resolve_binary_path()?;
        core_readiness::validate(&binary_path, config_content.as_bytes()).await?;
        if *self.status.lock().await == CoreStatus::Running
            && self.last_config.lock().await.as_deref() == Some(config_content)
            && endpoint.ready().await
        {
            return Ok(());
        }

        // ---- 阶段1: 状态守卫（短锁）----
        // Running: 先停止再重启；Starting: 视为并发重复调用，直接拒绝
        {
            let status_guard = self.status.lock().await;
            match *status_guard {
                CoreStatus::Running => {
                    info!("sing-box 已经在运行，准备重启...");
                    drop(status_guard);
                    self.stop_locked().await?;
                    // stop 已将状态置为 Stopped，此处无需再取锁
                }
                CoreStatus::Starting => {
                    return Err("sing-box 正在启动中，拒绝并发启动请求".to_string());
                }
                _ => {}
            }
        }

        // 新一轮启动 = 非主动停机（崩溃监督器依据）
        self.intentional_stop
            .store(false, std::sync::atomic::Ordering::SeqCst);

        // ---- 阶段2: 短锁置 Starting 后立即释放 ----
        *self.status.lock().await = CoreStatus::Starting;
        // 后续所有阶段在锁外进行，结束时统一提交最终状态

        // ---- 阶段3: 定位 sing-box 二进制路径 ----
        info!("找到 sing-box 二进制文件: {:?}", binary_path);

        // ---- 阶段4: 将配置内容写入缓存文件 ----
        // 服务端将配置写入 %ProgramData%\Auroweave\config\config.json，供 sing-box 读取
        let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
        let cache_dir = PathBuf::from(program_data).join("Auroweave").join("config");
        if let Err(e) = std::fs::create_dir_all(&cache_dir) {
            let err_msg = format!("创建服务缓存目录失败: {}", e);
            *self.status.lock().await = CoreStatus::Error(err_msg.clone());
            return Err(err_msg);
        }
        let config_path = cache_dir.join("config.json");
        let has_tun = config_content.contains("\"type\": \"tun\"") || config_content.contains("\"type\":\"tun\"");
        info!("正在写入服务缓存配置文件，总长度: {}, 是否携带 TUN inbound: {}", config_content.len(), has_tun);
        // 原子写入（tmp + rename）：直接 write 中途失败会留下半截 config.json，
        // 下次服务启动读到损坏文件即启动失败
        if let Err(e) = (|| -> std::io::Result<()> {
            let tmp_path = config_path.with_extension("json.tmp");
            std::fs::write(&tmp_path, config_content)?;
            std::fs::rename(&tmp_path, &config_path)?;
            Ok(())
        })() {
            let err_msg = format!("写入配置文件失败: {}", e);
            *self.status.lock().await = CoreStatus::Error(err_msg.clone());
            return Err(err_msg);
        }

        info!("启动 sing-box: {:?} run -c {:?}, 携带 TUN: {}", binary_path, config_path, has_tun);

        // ---- 阶段5: 拉起子进程（Windows 隐藏窗口） ----
        use std::process::Stdio;
        let mut cmd = tokio::process::Command::new(&binary_path);
        cmd.arg("--disable-color")
            .arg("run")
            .arg("-c")
            .arg(&config_path)
            .env("ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER", "true")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
            
        #[cfg(target_os = "windows")]
        {

            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let err_msg = format!("拉起 sing-box 进程失败: {}", e);
                *self.status.lock().await = CoreStatus::Error(err_msg.clone());
                return Err(err_msg);
            }
        };

        // ---- 阶段6: Windows Job Object 绑定 ----
        // 将 sing-box 进程绑定到 Job Object，确保 AuroDaemon 死后 sing-box 也必死
        // 故意泄漏 job 句柄，使其与 AuroDaemon 进程寿命绑定
        #[cfg(target_os = "windows")]
        if let Some(child_pid) = child.id() {
            unsafe {
                use windows_sys::Win32::System::JobObjects::{CreateJobObjectW, AssignProcessToJobObject, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE};
                use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
                use windows_sys::Win32::Foundation::CloseHandle;
                
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job != 0 {
                    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    let success = SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        &info as *const _ as *const std::ffi::c_void,
                        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32
                    );
                    if success != 0 {
                        let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, child_pid);
                        if proc_handle != 0 {
                            AssignProcessToJobObject(job, proc_handle);
                            CloseHandle(proc_handle);
                        }
                    }
                    // 注意：这里我们故意泄漏（不 Close） job 句柄。
                    // 这样 job object 就和当前的 AuroDaemon 进程寿命绑定在一起，
                    // AuroDaemon 退出时，操作系统会自动关闭 job 句柄，从而触发 KILL_ON_JOB_CLOSE 强制杀死 sing-box。
                }
            }
        }

        // ---- 阶段7: 日志转发（stdout/stderr → tracing） ----
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        // stderr 额外缓存到固定容量环形缓冲（上限 200 行），供早期退出检测时
        // 拼装错误信息；无上限 Vec 在内核长期运行狂刷日志时会无限增长
        let stderr_lines_arc = Arc::new(Mutex::new(std::collections::VecDeque::<String>::new()));
        if let Some(stderr_stream) = stderr {
            use tokio::io::{AsyncBufReadExt, BufReader};
            let arc_clone = stderr_lines_arc.clone();
            tokio::spawn(async move {
                const STDERR_RING_CAP: usize = 200;
                let mut reader = BufReader::new(stderr_stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    error!("[sing-box error] {}", line);
                    let mut buf = arc_clone.lock().await;
                    buf.push_back(line);
                    if buf.len() > STDERR_RING_CAP {
                        buf.pop_front();
                    }
                }
            });
        }

        if let Some(stdout_stream) = stdout {
            use tokio::io::{AsyncBufReadExt, BufReader};
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout_stream).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    info!("[sing-box] {}", line);
                }
            });
        }

        // ---- 阶段8: 早期退出检测（1.5 秒 try_wait，锁外进行） ----
        // 等待 1.5 秒后检查进程是否已退出（配置错误、端口冲突、权限不足等）
        // 检测结果保存在局部变量，不持锁等待，结束后短暂取锁提交最终状态
        let ready = endpoint.wait(std::time::Duration::from_secs(6)).await;

        let early_exit: Option<String> = match child.try_wait() {
            Ok(Some(exit_status)) => {
                let mut err_msg =
                    format!("sing-box 启动后立即退出，退出码: {:?}", exit_status.code());
                let lines = stderr_lines_arc.lock().await;
                if !lines.is_empty() {
                    err_msg = format!(
                        "{}\n详情: {}",
                        err_msg,
                        lines
                            .iter()
                            .rev()
                            .take(30)
                            .rev()
                            .cloned()
                            .collect::<Vec<String>>()
                            .join("\n")
                    );
                }
                Some(err_msg)
            }
            Ok(None) => {
                // 仍在运行
                None
            }
            Err(e) => {
                warn!("检查进程状态错误: {}", e);
                None
            }
        };

        // ---- 阶段9: 短暂重新获取锁，提交最终状态 ----
        if let Some(err_msg) = early_exit {
            *self.status.lock().await = CoreStatus::Stopped;
            return Err(err_msg);
        }

        if !ready {
            let _ = child.kill().await;
            *self.status.lock().await = CoreStatus::Stopped;
            return Err("服务内核未通过鉴权或 mixed 握手检查".into());
        }
        let pid_val = child.id().unwrap_or(0);
        // 记录进程启动时间，供 stop() 防范 PID 复用误杀
        let started_at = Self::get_process_creation_time(pid_val);
        *self.pid.lock().await = Some(pid_val);
        *self.started_at.lock().await = started_at;
        *self.status.lock().await = CoreStatus::Running;
        // 在此（而非函数入口）清除主动停机标记：Running→stop_locked→restart
        // 的重载路径中，stop_locked 会把标记置回 true，若不在 Running 提交前
        // 清零，新内核随后的崩溃会被监督器误判为「主动停机」而拒绝自愈
        self.intentional_stop
            .store(false, std::sync::atomic::Ordering::SeqCst);
        // 记录本次配置内容，崩溃自愈重启复用
        *self.last_config.lock().await = Some(config_content.to_string());

        // ---- 阶段10: 后台监听进程退出 ----
        // 将 child 的所有权转移到后台任务，避免多重 wait 卡死
        // 进程退出后自动清理 PID、启动时间记录和状态
        let pid_clone = self.pid.clone();
        let status_clone = self.status.clone();
        let started_at_clone = self.started_at.clone();
        
        // 开启监听进程退出的任务，将 child 的所有权直接转移进去，避免任何多重 wait 卡死
        tokio::spawn(async move {
            info!("开始监听 sing-box 进程退出 (PID: {})", pid_val);
            match child.wait().await {
                Ok(status) => {
                    info!("sing-box 进程 (PID: {}) 退出，状态为: {:?}", pid_val, status);
                }
                Err(e) => {
                    error!("监听进程 (PID: {}) 退出时发生异常: {}", pid_val, e);
                }
            }
            // 清理 PID、启动时间和状态
            *pid_clone.lock().await = None;
            *started_at_clone.lock().await = None;
            *status_clone.lock().await = CoreStatus::Stopped;
        });

        info!("sing-box 托管进程启动成功，PID: {}", pid_val);
        Ok(())
    }

    /// 停止 sing-box 子进程
    ///
    /// 停止流程：
    /// 1. 取出 PID 与记录的启动时间（take 后字段为 None）
    /// 2. PID 复用校验：比对目标 PID 进程的当前启动时间与拉起时记录值，
    ///    不一致说明原进程已退出、PID 已被系统复用到无关进程，拒绝 kill
    /// 3. 通过 `tokio::task::spawn_blocking` 执行 taskkill 强杀
    ///    （外部进程创建是阻塞调用，移出异步 worker 线程；单次调用阻塞时长
    ///    通常在 100ms 内，可控）
    /// 4. 等待 500ms 确保进程释放资源
    /// 5. 更新状态为 Stopped
    pub async fn stop(&self) -> Result<(), String> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.stop_locked().await
    }

    /// stop 的锁内实现（调用方必须已持有 lifecycle_lock）
    async fn stop_locked(&self) -> Result<(), String> {
        // 先置主动停机标记再杀进程：崩溃监督器据此不把本次退出当崩溃重启
        self.intentional_stop
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let (pid_opt, started_at) = {
            let mut pid_guard = self.pid.lock().await;
            let mut started_guard = self.started_at.lock().await;
            (pid_guard.take(), started_guard.take())
        };

        if let Some(pid) = pid_opt {
            // PID 复用校验：kill 前比对进程当前启动时间与拉起时记录的值
            let creation_now = Self::get_process_creation_time(pid);
            if let Some(recorded) = started_at {
                if creation_now != Some(recorded) {
                    // 原 sing-box 进程已退出，该 PID 现在属于某个无关的新进程，
                    // 强杀会误杀无辜进程——拒绝 kill，仅记录状态
                    warn!(
                        "PID {} 的进程启动时间与拉起时不符（疑似 PID 复用），跳过 taskkill 防止误杀无关进程",
                        pid
                    );
                    *self.status.lock().await = CoreStatus::Stopped;
                    return Ok(());
                }
            }

            info!("正在终止 sing-box 进程 (PID: {})...", pid);
            Self::kill_process_by_pid(pid).await;
            
            // 简单等待一下以确保进程释放
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            info!("sing-box 进程 (PID: {}) 终止命令已发出", pid);
        }

        *self.status.lock().await = CoreStatus::Stopped;
        Ok(())
    }

    /// 通过 PID 强制终止进程
    ///
    /// Windows: 使用 `taskkill /F /PID` 强制终止；
    /// 外部进程创建（Command::status）是阻塞调用，包装在
    /// `tokio::task::spawn_blocking` 中执行，避免占用异步 worker 线程。
    /// 单次 taskkill 的阻塞时长可控（进程创建通常 < 100ms）。
    ///
    /// Unix: 使用 `kill -9 <pid>` 强制终止（阻塞时长同样可控）
    async fn kill_process_by_pid(pid: u32) {
        #[cfg(target_os = "windows")]
        {
            // PID 复用防护见 stop()：调用前已比对进程启动时间
            let _ = tokio::task::spawn_blocking(move || {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                let _ = std::process::Command::new("taskkill")
                    .arg("/F")
                    .arg("/PID")
                    .arg(pid.to_string())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
            })
            .await;
        }
        #[cfg(not(target_os = "windows"))]
        {
            // Unix 下 kill(1) 调用本身耗时极短（无进程创建开销），无需 spawn_blocking
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::process::Command::new("kill")
                    .arg("-9")
                    .arg(pid.to_string())
                    .status();
            })
            .await;
        }
    }

    /// 查询指定 PID 进程的创建时间（Windows FILETIME，100ns 刻度，u64）
    ///
    /// 用于 PID 复用检测：同一 PID 在不同时期对应不同进程时，创建时间必然不同。
    /// 非 Windows 平台或查询失败（进程已退出/权限不足）返回 None。
    fn get_process_creation_time(pid: u32) -> Option<u64> {
        #[cfg(target_os = "windows")]
        {
            // windows-sys 0.52 的 Win32_System_Threading feature 已包含
            // GetProcessTimes / OpenProcess / CloseHandle，无需新增依赖
            use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
            use windows_sys::Win32::System::Threading::{
                OpenProcess, GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION,
            };

            unsafe {
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if handle == 0 {
                    return None;
                }
                let mut creation: FILETIME = std::mem::zeroed();
                let mut exit_time: FILETIME = std::mem::zeroed();
                let mut kernel: FILETIME = std::mem::zeroed();
                let mut user: FILETIME = std::mem::zeroed();
                let ok = GetProcessTimes(
                    handle,
                    &mut creation,
                    &mut exit_time,
                    &mut kernel,
                    &mut user,
                );
                CloseHandle(handle);
                if ok == 0 {
                    return None;
                }
                Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            // 非 Windows 平台无 FILETIME 概念，返回 None（stop() 会跳过复用校验）
            let _ = pid;
            None
        }
    }

    /// 崩溃自愈监督任务：进程内常驻，观测 Running→Stopped 的非主动迁移即重启
    ///
    /// 服务模式下没有 GUI 侧 proxy_guard 兜底——内核 OOM/崩溃后旧实现只把状态
    /// 置为 Stopped，代理静默失效直到用户手动干预。此处按有限次指数退避
    /// （1s/4s/16s）自动重启，复用最近一次成功启动的配置内容；重启用尽后放弃，
    /// 等待 IPC 下发新配置时恢复。
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn spawn_crash_supervisor(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut was_running = false;
            let mut consecutive: u32 = 0;
            let mut last_start = tokio::time::Instant::now();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                // 稳定运行足够久后重置计数，避免长期抖动累积触发放弃
                let (status, _) = self.get_status().await;
                match status {
                    CoreStatus::Running => {
                        if !was_running {
                            last_start = tokio::time::Instant::now();
                        }
                        if last_start.elapsed().as_secs() > Self::STABLE_RUNTIME_SECS {
                            consecutive = 0;
                        }
                        was_running = true;
                    }
                    CoreStatus::Stopped | CoreStatus::Error(_) if was_running => {
                        was_running = false;
                        if self
                            .intentional_stop
                            .load(std::sync::atomic::Ordering::SeqCst)
                        {
                            continue; // 主动停机（SHUTDOWN_CORE/RELOAD_CONFIG），不重启
                        }
                        consecutive += 1;
                        if consecutive > Self::MAX_CONSECUTIVE_RESTARTS {
                            error!(
                                "[core_manager] sing-box 连续崩溃 {} 次，放弃自动重启",
                                Self::MAX_CONSECUTIVE_RESTARTS
                            );
                            continue;
                        }
                        let delay = Self::RESTART_BACKOFF_SECS
                            [((consecutive - 1) as usize).min(Self::RESTART_BACKOFF_SECS.len() - 1)];
                        warn!(
                            "[core_manager] 检测到 sing-box 异常退出，{}s 后自动重启（第 {}/{} 次）",
                            delay, consecutive, Self::MAX_CONSECUTIVE_RESTARTS
                        );
                        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                        // 退避窗口内可能有新的 IPC 指令（RELOAD_CONFIG/SHUTDOWN_CORE）：
                        // 仅当仍为 Stopped 且非主动停机时才执行重启
                        let (cur_status, _) = self.get_status().await;
                        if !matches!(cur_status, CoreStatus::Stopped | CoreStatus::Error(_))
                            || self
                                .intentional_stop
                                .load(std::sync::atomic::Ordering::SeqCst)
                        {
                            continue;
                        }
                        let Some(cfg) = self.last_config.lock().await.clone() else {
                            continue;
                        };
                        let _lifecycle = self.lifecycle_lock.lock().await;
                        if self
                            .intentional_stop
                            .load(std::sync::atomic::Ordering::SeqCst)
                            || !matches!(
                                *self.status.lock().await,
                                CoreStatus::Stopped | CoreStatus::Error(_)
                            )
                        {
                            continue;
                        }
                        was_running = true;
                        match self.start_locked(&cfg).await {
                            Ok(()) => {
                                warn!(
                                    "[core_manager] sing-box 已自动重启（第 {} 次尝试成功）",
                                    consecutive
                                );
                                last_start = tokio::time::Instant::now();
                            }
                            Err(e) => {
                                error!(
                                    "[core_manager] 自动重启失败（第 {}/{} 次）: {}",
                                    consecutive,
                                    Self::MAX_CONSECUTIVE_RESTARTS,
                                    e
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    /// 解析 sing-box 二进制路径
    ///
    /// 候选目录：仅当前运行中 exe 的同级目录（生产环境为已加锁的
    /// `%ProgramData%\Auroweave\bin`，计划任务模式为同一 bin 目录）。
    /// 安全说明：历史版本曾包含指向源码树的
    /// `../../../src-tauri/sidecar-bin/windows-x64` 调试候选路径，
    /// 允许在开发目录（普通用户可写）放置 sing-box 并被 SYSTEM 服务加载执行，
    /// 该路径已删除。
    ///
    /// 在候选目录内按文件修改时间选择最新版本（支持多版本共存场景）。
    fn resolve_binary_path() -> Result<PathBuf, String> {
        // 路径决策已收敛到 utils（服务侧唯一真源），与 GUI 侧 core_paths 同规则。
        // 安全说明：候选目录已不含指向源码树/开发目录的路径，
        // 因此普通用户无法往 SYSTEM 会加载的目录里塞入可执行文件。
        crate::utils::resolve_core_binary()
            .ok_or_else(|| "未找到 sing-box 内核二进制".to_string())
    }
}
