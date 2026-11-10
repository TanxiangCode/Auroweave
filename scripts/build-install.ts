/**
 * 作者: TanXiang
 * 日期: 2026/9/27
 * 描述: 一键打包并安装到当前操作系统（Windows / macOS / Linux 自动分流）
 * 依赖: Node.js >= 18，tsx（以 npm script 方式调用）
 *
 * 流程：
 *   1. `tauri build`（可用 --skip-build 跳过，只跑安装）
 *   2. 定位产物目录（向 cargo 询问 target_directory，见 resolveBundleDir）
 *   3. 平台化安装：
 *      - Windows: NSIS `*.exe` 走 `/S` 静默（提权），无 NSIS 则退到 MSI（msiexec /qn 提权）
 *      - macOS:   关闭运行中的进程 → 覆盖替换 /Applications/Auroweave.app → 去隔离属性
 *      - Linux:   `.deb` 走 apt/dpkg、`.rpm` 走 rpm、`.AppImage` 落到 ~/.local/bin
 *   4. 安装成功后清理 `<target>/release` 构建缓存（实测 2.5G+）释放空间
 *      （显式 opt-in：需 --clean，npm script 默认携带）
 *
 * 用法:
 *   npm run build:install                     # 打包 + 安装 + 清理 release（默认带 --clean，安装后自动拉起新应用）
 *   npm run build:install -- --skip-build     # 跳过打包，只安装已有产物
 *   npm run build:install -- --keep-release   # 安装后保留 release 构建缓存（--no-clean 同义）
 *   npm run build:install -- --no-launch      # 安装完成后不自动拉起应用
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";

const ROOT = path.resolve(process.cwd());
const APP_NAME = "Auroweave";
const MAC_APP_DIR = "/Applications";

/**
 * 定位 tauri 产物的 bundle 目录。
 *
 * 不能写死 `src-tauri/target/release/bundle`：本仓根 Cargo.toml 是 workspace
 * （成员含 src-tauri 与 crates/auroweave-svc），cargo 会把 target 统一放在
 * **workspace 根**，即 `target/release/bundle`。写死 src-tauri/target 在
 * workspace 布局下永远找不到产物。
 *
 * 以 `cargo metadata` 的 target_directory 为准（自动覆盖 CARGO_TARGET_DIR 与
 * 自定义 .cargo/config.toml）；cargo 不可用时退回两个常见布局，并取实际存在的那个。
 */
function resolveTargetDir(): string {
  const meta = spawnSync("cargo", ["metadata", "--format-version", "1", "--no-deps"], {
    encoding: "utf8",
  });
  if (meta.status === 0 && meta.stdout) {
    try {
      const target = JSON.parse(meta.stdout).target_directory as string | undefined;
      if (target) {
        return target;
      }
    } catch {
      // metadata 解析失败时走下面的兜底，不该因此中断安装
    }
  }

  const candidates = [
    path.join(ROOT, "target"),
    path.join(ROOT, "src-tauri", "target"),
  ];
  return candidates.find((p) => fs.existsSync(p)) ?? candidates[0];
}

function resolveBundleDir(): string {
  const targetDir = resolveTargetDir();
  return path.join(targetDir, "release", "bundle");
}

// 用 let：buildApp() 会在打包后重新解析一次——构建前目录可能还不存在，
// 那时探测只能落到 fallback 路径。
let BUNDLE_DIR = resolveBundleDir();

const args = process.argv.slice(2);
const skipBuild = args.includes("--skip-build");
// 清理为显式 opt-in：npm script 默认携带 --clean；--keep-release / --no-clean 优先
const cleanRelease = args.includes("--clean");
const keepRelease = args.includes("--keep-release") || args.includes("--no-clean");
// 默认在安装后自动拉起应用；显式传 --no-launch 时跳过拉起
const noLaunch = args.includes("--no-launch");

function log(msg: string) {
  console.log(`[build:install] ${msg}`);
}

function die(msg: string): never {
  console.error(`[build:install] ❌ ${msg}`);
  process.exit(1);
}

/** 执行外部命令；stdio 继承，保证 sudo 密码提示与安装日志可见 */
function run(cmd: string, cmdArgs: string[]): void {
  const res = spawnSync(cmd, cmdArgs, { stdio: "inherit" });
  if (res.error) die(`执行 ${cmd} 失败：${res.error.message}`);
  if (res.status !== 0) die(`命令退出码 ${res.status}：${cmd} ${cmdArgs.join(" ")}`);
}

/** 递归收集 bundle 目录下匹配扩展名的文件，按修改时间倒序（取最新一次构建） */
function findArtifacts(exts: string[]): string[] {
  if (!fs.existsSync(BUNDLE_DIR)) return [];
  const found: string[] = [];
  const walk = (dir: string) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      const matched = exts.some((ext) => entry.name.toLowerCase().endsWith(ext));
      if (matched) found.push(full);
      else if (entry.isDirectory()) walk(full);
    }
  };
  walk(BUNDLE_DIR);
  return found.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
}

function newest(files: string[], label: string): string {
  if (files.length === 0) {
    die(
      `未在 ${BUNDLE_DIR} 找到 ${label} 产物。` +
        (skipBuild ? "（当前是 --skip-build，请先执行一次 npm run build:installer）" : "")
    );
  }
  const picked = files[0];
  log(`选用产物：${path.relative(ROOT, picked)}`);
  return picked;
}

/** 打包开始时间：tauri build 失败时据此甄别「本次新产物」与「上次的残留」 */
let buildStartedAt = 0;

/** 产物是否本次构建新产出。.app 是目录，目录 mtime 只在直接子项增删时变化，补看内部文件 */
function isFreshArtifact(p: string): boolean {
  const fresh = (f: string) => {
    try {
      return fs.statSync(f).mtimeMs >= buildStartedAt;
    } catch {
      return false;
    }
  };
  if (fresh(p)) return true;
  if (p.toLowerCase().endsWith(".app")) {
    if (fresh(path.join(p, "Contents", "Info.plist"))) return true;
    const macOSDir = path.join(p, "Contents", "MacOS");
    try {
      for (const entry of fs.readdirSync(macOSDir)) {
        if (fresh(path.join(macOSDir, entry))) return true;
      }
    } catch {
      // .app 结构异常时忽略，交回 installXxx 报「未找到产物」
    }
  }
  return false;
}

/** 各平台 installXxx 实际消费的产物类型，用于打包失败时判断能否继续安装 */
function installableExts(): string[] {
  if (process.platform === "win32") return [".exe", ".msi"];
  if (process.platform === "darwin") return [".app"];
  return [".deb", ".rpm", ".appimage"];
}

/**
 * 更新产物签名私钥。tauri.conf.json 配了 updater pubkey 且
 * bundle.createUpdaterArtifacts=true，tauri build 末尾必须给 .app.tar.gz 签名，
 * 缺 key 时整个构建失败（"A public key has been found, but no private key"），
 * 安装步骤被连带跳过。本机约定：`npx tauri signer generate -w ~/.tauri/<app>.key`
 * 生成的私钥（无密码）。环境变量已配置（CI / 手动 export）时尊重现状；
 * 否则自动注入本机私钥路径（build 命令的 TAURI_SIGNING_PRIVATE_KEY 接受路径）。
 */
function ensureSigningKey(): void {
  if (process.env.TAURI_SIGNING_PRIVATE_KEY || process.env.TAURI_SIGNING_PRIVATE_KEY_PATH) return;
  const homeKey = path.join(os.homedir(), ".tauri", `${APP_NAME.toLowerCase()}.key`);
  if (fs.existsSync(homeKey)) {
    process.env.TAURI_SIGNING_PRIVATE_KEY = homeKey;
    // 空密码显式声明：密钥是 minisign 加密格式，缺该变量可能触发交互索要密码挂住构建
    if (!process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD) {
      process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "";
    }
    log(`签名私钥：自动使用 ${homeKey.replace(os.homedir(), "~")}`);
    return;
  }
  log(
    "⚠ 未找到更新产物签名私钥：tauri build 将在签名步骤失败。本地安装不受影响" +
      "（继续安装已生成产物）；发布 release 需恢复 " +
      `${homeKey.replace(os.homedir(), "~")} 或设置 TAURI_SIGNING_PRIVATE_KEY` +
      "（注意：更换密钥会导致已发布的旧版本无法升级）"
  );
}

/**
 * 本机代码签名身份（仅 macOS 安装链路）。
 *
 * 不配置时 tauri 产出的是 adhoc/linker-signed 包，身份是 `auroweave-<hash>`
 * 这种每次构建换一次的临时值，内核校验签名不过（AMFI: "has no CMS blob"）、
 * `TeamIdentifier=not set`。macOS 15+ 的「本地网络」隐私门对这种身份**连询问
 * 都不发起**：App 访问局域网被合成为 EHOSTUNREACH(os error 65)，设置里的开关
 * 显示「已允许」也照拒。2026-10-23 实测——`tccutil reset All` 清空全部授权后
 * 用 adhoc 产物重试，无弹窗、仍 65；换用带 TeamID 的真实身份重新构建后，同一次
 * 刷新即抓取成功。局域网订阅源（NAS / 自建订阅管理器）只有签名后才可用。
 *
 * 只在本机安装时注入：CI（.github/workflows/release.yml）不设该变量，
 * 产物保持原样，避免在 GitHub runner 上因找不到证书而构建失败。
 *
 * 身份必须用 SHA-1 而非名称传给 codesign：本机证书 CN 含中文
 * （`Apple Development: 翔 谭 (UD7G23QPMB)`），按名查找会让 codesign 报
 * `unknown exception` 且不带任何原因（2026-10-23 实测：同一身份 `-s <SHA-1>`
 * exit 0、`-s "<CN>"` exit 1），Tauri 只透传名称，故在此完成名→SHA-1 的转换。
 */
function ensureCodesignIdentity(): void {
  if (process.platform !== "darwin" || process.env.APPLE_SIGNING_IDENTITY) return;
  const found = spawnSync("security", ["find-identity", "-v", "-p", "codesigning"], {
    encoding: "utf8",
  });
  const m = found.stdout?.match(/^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"(Apple Development[^"]*)"/m);
  if (!m) {
    log(
      "⚠ 钥匙串里没有可用的 Apple Development 证书，产物保持 adhoc 签名：" +
        "局域网订阅源会被 macOS 本地网络门拒绝（errno 65）"
    );
    return;
  }
  process.env.APPLE_SIGNING_IDENTITY = m[1];
  log(`代码签名身份：${m[2]}  (${m[1]})`);
}

/**
 * Windows 平台在构建主程序前，先行编译提权守护进程 AuroDaemon
 * 并同步拷贝到 src-tauri/resources/AuroDaemon.exe 供 Tauri 打包入资源。
 */
function buildWindowsDaemon(): void {
  if (process.platform !== "win32") return;
  log("正在编译 Windows 提权守护进程 (AuroDaemon release)...");
  const res = spawnSync("cargo", ["build", "--release", "-p", "AuroDaemon"], {
    stdio: "inherit",
    shell: true,
  });
  if (res.error) die(`编译 AuroDaemon 失败：${res.error.message}`);
  if (res.status !== 0) die(`编译 AuroDaemon 退出码非 0：${res.status}`);

  const targetDir = resolveTargetDir();
  const builtDaemon = path.join(targetDir, "release", "AuroDaemon.exe");
  if (!fs.existsSync(builtDaemon)) {
    die(`未找到编译生成的 AuroDaemon.exe：${builtDaemon}`);
  }

  const destDir = path.join(ROOT, "src-tauri", "resources");
  if (!fs.existsSync(destDir)) {
    fs.mkdirSync(destDir, { recursive: true });
  }
  const destDaemon = path.join(destDir, "AuroDaemon.exe");
  fs.copyFileSync(builtDaemon, destDaemon);
  log(`已同步 AuroDaemon.exe 到资源目录：${destDaemon}`);
}

// 记录构建开始前应用是否在运行（Windows 下在构建前即先行退出，防止锁定产物或 TUN 异常阻塞打包）
let windowsWasRunningBeforeBuild = false;

/**
 * Windows 下优雅停止正在运行的 Auroweave 及其子进程/计划任务守护进程：
 * 1. 先发送非强制关闭信号（taskkill /IM auroweave.exe），触发主程序 ExitRequested 钩子通过 IPC
 *    发送 SHUTDOWN_DAEMON 优雅回收提权的 AuroDaemon 与 sing-box；
 * 2. 触发 schtasks /end 终止计划任务；
 * 3. 轮询等待最多 2.5 秒，若仍有残留再降级执行 /F /T 强杀。
 */
function stopWindowsRunningProcesses(): void {
  if (process.platform !== "win32") return;
  log("Windows：检测到 Auroweave 正在运行，正在优雅退出进程以确保构建与安装不被锁定…");
  spawnSync("taskkill", ["/IM", "auroweave.exe"], { stdio: "ignore" });
  spawnSync("schtasks", ["/end", "/tn", "AuroweaveDirectTunTask"], { stdio: "ignore" });

  spawnSync(
    "powershell",
    [
      "-NoProfile",
      "-Command",
      "for ($i = 0; $i -lt 10; $i++) { if (-not (Get-Process -Name 'auroweave','AuroDaemon','sing-box*' -ErrorAction SilentlyContinue)) { break }; Start-Sleep -Milliseconds 250 }",
    ],
    { stdio: "ignore" }
  );

  spawnSync("taskkill", ["/F", "/T", "/IM", "auroweave.exe"], { stdio: "ignore" });
  spawnSync("taskkill", ["/F", "/IM", "sing-box*"], { stdio: "ignore" });
  spawnSync("taskkill", ["/F", "/IM", "aurodaemon*"], { stdio: "ignore" });
}

/**
 * 规范化并清理 src-tauri/sidecar-bin 各平台子目录下的 sing-box 二进制：
 * 1. 统一重命名为无版本号的标准文件名（Windows 为 sing-box.exe，Unix 为 sing-box）；
 * 2. 清理所有带版本号的历史遗留内核文件，防止 makensis/打包器重复压缩多份历史内核。
 */
function pruneOldSidecarBinaries(): void {
  const sidecarRoot = path.join(ROOT, "src-tauri", "sidecar-bin");
  if (!fs.existsSync(sidecarRoot)) return;
  for (const sub of fs.readdirSync(sidecarRoot, { withFileTypes: true })) {
    if (!sub.isDirectory()) continue;
    const platDir = path.join(sidecarRoot, sub.name);
    const isWindows = sub.name.toLowerCase().includes("windows");
    const canonicalName = isWindows ? "sing-box.exe" : "sing-box";
    const canonicalPath = path.join(platDir, canonicalName);

    // 如果尚未存在标准命名的 sing-box，找最新的一份历史文件就地重命名
    if (!fs.existsSync(canonicalPath)) {
      const candidates = fs
        .readdirSync(platDir, { withFileTypes: true })
        .filter((e) => e.isFile() && e.name.toLowerCase().startsWith("sing-box-"))
        .map((e) => path.join(platDir, e.name))
        .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
      if (candidates.length > 0) {
        try {
          fs.renameSync(candidates[0], canonicalPath);
          log(`已规范化内核文件名：${path.relative(ROOT, candidates[0])} → ${canonicalName}`);
        } catch (e) {
          log(`⚠ 重命名内核失败：${(e as Error).message}`);
        }
      }
    }

    // 清理所有非标准命名的历史版本内核（如 sing-box-1.14.0-beta.3.exe）
    for (const entry of fs.readdirSync(platDir, { withFileTypes: true })) {
      if (!entry.isFile()) continue;
      if (entry.name !== canonicalName && entry.name.toLowerCase().startsWith("sing-box")) {
        const stalePath = path.join(platDir, entry.name);
        try {
          fs.unlinkSync(stalePath);
          log(`已清理历史冗余内核：${path.relative(ROOT, stalePath)}`);
        } catch {
          // 忽略清理异常
        }
      }
    }
  }
}

function buildApp() {
  if (process.platform === "win32" && isAppRunning()) {
    windowsWasRunningBeforeBuild = true;
    stopWindowsRunningProcesses();
  }
  pruneOldSidecarBinaries();
  buildWindowsDaemon();
  log("开始 tauri build（release）…");
  ensureSigningKey();
  ensureCodesignIdentity();
  buildStartedAt = Date.now();
  // macOS 本地安装只消费 .app（跳过 DMG）；Windows 本地安装只消费 NSIS（跳过耗时的 WiX MSI 双重压缩）
  const buildCmd =
    process.platform === "darwin"
      ? "npm run build:installer -- --bundles app"
      : process.platform === "win32"
        ? "npm run build:installer -- --bundles nsis"
        : "npm run build:installer";
  const res = spawnSync(buildCmd, { stdio: "inherit", shell: true });
  // 打包链是「先出 .app/安装包，再打 dmg、再出更新产物」：后段失败（hdiutil
  // 卡死、磁盘满……）不该顺带葬送安装。本次构建已产出可安装产物就继续装，
  // 仅有上次残留时照旧退出——installXxx 对「产物缺失」有更具体的报错。
  if (res.error) die(`执行 npm run build:installer 失败：${res.error.message}`);
  if (res.status !== 0) {
    BUNDLE_DIR = resolveBundleDir();
    const fresh = findArtifacts(installableExts()).some((f) => isFreshArtifact(f));
    if (!fresh) die(`tauri build 失败（退出码 ${res.status}），且未发现本次构建的可安装产物`);
    log(`⚠ tauri build 退出码 ${res.status}，但本次构建的安装产物已生成，继续安装…`);
    return;
  }
  // 构建前 BUNDLE_DIR 可能只探测到 fallback 路径；此刻目录已存在，重新解析一次
  BUNDLE_DIR = resolveBundleDir();
}

function isAppRunning(): boolean {
  if (process.platform === "win32") {
    try {
      const res = spawnSync("tasklist", ["/FI", "IMAGENAME eq auroweave.exe"], { encoding: "utf8" });
      return res.status === 0 && res.stdout.toLowerCase().includes("auroweave.exe");
    } catch {
      return false;
    }
  }
  if (process.platform === "darwin") {
    try {
      const res = spawnSync("pgrep", ["-f", `${APP_NAME}.app/Contents/MacOS`], { encoding: "utf8" });
      return res.status === 0 && Boolean(res.stdout && res.stdout.trim().length > 0);
    } catch {
      return false;
    }
  }
  if (process.platform === "linux") {
    try {
      const res = spawnSync("pgrep", ["-f", APP_NAME.toLowerCase()], { encoding: "utf8" });
      return res.status === 0 && Boolean(res.stdout && res.stdout.trim().length > 0);
    } catch {
      return false;
    }
  }
  return false;
}

/**
 * 定位已安装应用的绝对可执行路径。
 * 覆盖当前用户 AppData、Program Files、Program Files (x86) 及注册表 Uninstall 项。
 */
function resolveInstalledExe(): string | null {
  if (process.platform === "win32") {
    const localAppData =
      process.env.LOCALAPPDATA ||
      (process.env.USERPROFILE ? path.join(process.env.USERPROFILE, "AppData", "Local") : "");
    const programFiles = process.env.PROGRAMFILES || "C:\\Program Files";
    const programFilesX86 = process.env["PROGRAMFILES(X86)"] || "C:\\Program Files (x86)";

    const candidates = [
      path.join(localAppData, APP_NAME, "auroweave.exe"),
      path.join(localAppData, "Programs", APP_NAME, "auroweave.exe"),
      path.join(programFiles, APP_NAME, "auroweave.exe"),
      path.join(programFilesX86, APP_NAME, "auroweave.exe"),
    ];

    for (const p of candidates) {
      if (p && fs.existsSync(p)) return p;
    }

    // 注册表 Uninstall 键检索（HKCU 与 HKLM）
    try {
      const regRes = spawnSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          `$entry = Get-ItemProperty -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Auroweave','HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Auroweave' -ErrorAction SilentlyContinue | Select-Object -First 1;
          if ($entry) {
            $loc = if ($entry.InstallLocation) { Join-Path ($entry.InstallLocation.Trim('"')) 'auroweave.exe' } else { $entry.DisplayIcon.Trim('"') };
            if ($loc -and (Test-Path $loc)) { Write-Output $loc }
          }`,
        ],
        { encoding: "utf8" }
      );
      const regPath = regRes.stdout?.trim();
      if (regPath && fs.existsSync(regPath)) return regPath;
    } catch {
      // 忽略注册表查询异常
    }
  } else if (process.platform === "darwin") {
    const target = path.join(MAC_APP_DIR, `${APP_NAME}.app`);
    if (fs.existsSync(target)) return target;
  } else if (process.platform === "linux") {
    const bin = path.join(os.homedir(), ".local", "bin", APP_NAME.toLowerCase());
    if (fs.existsSync(bin)) return bin;
  }
  return null;
}

/**
 * 获取当前正在运行的应用进程 PID（若未运行返回 null）
 */
function getRunningAppPid(): number | null {
  if (process.platform === "win32") {
    try {
      const res = spawnSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          "(Get-Process -Name 'auroweave' -ErrorAction SilentlyContinue | Select-Object -First 1).Id",
        ],
        { encoding: "utf8" }
      );
      const pid = parseInt(res.stdout?.trim() || "", 10);
      return Number.isFinite(pid) ? pid : null;
    } catch {
      return null;
    }
  } else if (process.platform === "darwin") {
    try {
      const res = spawnSync("pgrep", ["-f", `${APP_NAME}.app/Contents/MacOS`], { encoding: "utf8" });
      const pid = parseInt(res.stdout?.trim().split("\n")[0] || "", 10);
      return Number.isFinite(pid) ? pid : null;
    } catch {
      return null;
    }
  } else if (process.platform === "linux") {
    try {
      const res = spawnSync("pgrep", ["-f", APP_NAME.toLowerCase()], { encoding: "utf8" });
      const pid = parseInt(res.stdout?.trim().split("\n")[0] || "", 10);
      return Number.isFinite(pid) ? pid : null;
    } catch {
      return null;
    }
  }
  return null;
}

/**
 * 后台脱离拉起新安装的应用，并轮询校验其实际进程是否真正启动成功（遵守红线：别信 exit 0）
 */
function launchInstalledApp(targetExe: string): boolean {
  log(`正在后台脱离拉起新安装的 ${APP_NAME} (${targetExe})…`);
  const workDir = path.dirname(targetExe);

  if (process.platform === "win32") {
    try {
      // 优先通过 PowerShell 的 Start-Process 启动，指定 -WorkingDirectory 确保工作目录对齐，
      // 通过 Windows Shell 启动能够彻底脱离 Node.js 的 Job Object 和父控制台生命周期
      const launchRes = spawnSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          `Start-Process -FilePath '${targetExe}' -WorkingDirectory '${workDir}'`,
        ],
        { stdio: "ignore" }
      );
      if (launchRes.error) {
        log(`⚠ PowerShell Start-Process 启动遇到异常: ${launchRes.error.message}，降级尝试 Node detached spawn…`);
        const child = spawn(targetExe, [], {
          cwd: workDir,
          detached: true,
          stdio: "ignore",
        });
        child.unref();
      }
    } catch (e) {
      log(`⚠ 启动异常: ${(e as Error).message}，降级尝试 Node detached spawn…`);
      const child = spawn(targetExe, [], {
        cwd: workDir,
        detached: true,
        stdio: "ignore",
      });
      child.unref();
    }
  } else if (process.platform === "darwin") {
    spawnSync("open", [targetExe], { stdio: "ignore" });
  } else if (process.platform === "linux") {
    spawnSync("gtk-launch", [APP_NAME.toLowerCase()], { stdio: "ignore" });
  }

  // 严格校验真实进程是否存活（别信 exit 0）
  log("正在校验应用进程启动状态…");
  const startTime = Date.now();
  const timeoutMs = 6000;
  while (Date.now() - startTime < timeoutMs) {
    const pid = getRunningAppPid();
    if (pid !== null) {
      log(`✅ 成功拉起 ${APP_NAME} 进程 (PID: ${pid})，应用运行正常`);
      return true;
    }
    spawnSync("powershell", ["-NoProfile", "-Command", "Start-Sleep -Milliseconds 300"], {
      stdio: "ignore",
    });
  }

  log(`⚠ 警告：在 ${timeoutMs / 1000} 秒内未检测到 ${APP_NAME} 活跃进程，请检查是否被安全软件拦截或路径异常`);
  return false;
}

function installWindows() {
  const currentlyRunning = isAppRunning();
  const wasRunning = windowsWasRunningBeforeBuild || currentlyRunning;
  if (currentlyRunning) {
    stopWindowsRunningProcesses();
  } else if (!windowsWasRunningBeforeBuild) {
    log("Windows：Auroweave 未在运行，直接安装…");
  }

  const exe = findArtifacts([".exe"]);
  // NSIS 产物名为 <App>_<version>_x64-setup.exe，优先用它
  const nsisSetup = exe.find((f) => /-setup\.exe$/i.test(path.basename(f)));
  if (nsisSetup) {
    log("Windows：静默运行 NSIS 安装器…");
    // NSIS 默认优先直接静默安装（Tauri 默认当前用户目录安装）；受限或全机安装时退到 RunAs 提权
    run("powershell", [
      "-NoProfile",
      "-Command",
      `try { Start-Process -FilePath '${nsisSetup}' -ArgumentList '/S' -Wait -ErrorAction Stop } catch { Start-Process -FilePath '${nsisSetup}' -ArgumentList '/S' -Verb RunAs -Wait }`,
    ]);
    log("安装完成：NSIS installer 已退出");
  } else {
    const msi = findArtifacts([".msi"]);
    if (msi.length === 0) die("既没有 NSIS 安装器也没有 MSI 产物，无法安装。");
    const msiFile = newest(msi, "MSI");
    log("Windows：静默安装 MSI…");
    run("powershell", [
      "-NoProfile",
      "-Command",
      `try { Start-Process -FilePath 'msiexec.exe' -ArgumentList '/i','${msiFile}','/qn','/norestart' -Wait -ErrorAction Stop } catch { Start-Process -FilePath 'msiexec.exe' -ArgumentList '/i','${msiFile}','/qn','/norestart' -Verb RunAs -Wait }`,
    ]);
    log("安装完成：MSI installed");
  }

  if (noLaunch) {
    log("Windows：指定了 --no-launch，跳过应用拉起");
    return;
  }

  const targetExe = resolveInstalledExe();
  if (!targetExe) {
    log("⚠ 未能定位到安装后的 auroweave.exe 路径，跳过自动拉起");
    return;
  }

  if (wasRunning) {
    log("Windows：检测到安装前应用处于运行状态，正在重新拉起…");
  } else {
    log("Windows：安装完成，正在后台拉起新安装的应用…");
  }

  launchInstalledApp(targetExe);
}

/** ditto 保留扩展属性与签名，比 cp -R 更适合 macOS .app 覆盖安装 */
function copyAppArgs(src: string, dest: string): string[] {
  if (fs.existsSync("/usr/bin/ditto")) return ["/usr/bin/ditto", src, dest];
  return ["cp", "-R", src, dest];
}

function installMac() {
  // tauri build 一定产出 macos/Auroweave.app，直接用它
  let appPath = path.join(BUNDLE_DIR, "macos", `${APP_NAME}.app`);
  if (!fs.existsSync(appPath)) {
    const app = findArtifacts([".app"]);
    if (app.length === 0) die(`未找到 ${APP_NAME}.app（${path.relative(ROOT, appPath)}）`);
    appPath = newest(app, "app");
  }

  const target = path.join(MAC_APP_DIR, `${APP_NAME}.app`);
  log(`macOS：安装 → ${target}`);

  const wasRunning = isAppRunning();
  if (wasRunning) {
    log("macOS：检测到 Auroweave 正在运行，正在退出进程以安全覆盖安装…");
    spawnSync("pkill", ["-f", `${APP_NAME}.app/Contents/MacOS`], { stdio: "ignore" });
    // 等待进程完全释放文件
    const deadline = Date.now() + 2000;
    while (isAppRunning() && Date.now() < deadline) {
      spawnSync("sleep", ["0.1"]);
    }
  } else {
    log("macOS：Auroweave 未在运行，直接覆盖安装…");
  }

  if (fs.existsSync(target)) fs.rmSync(target, { recursive: true, force: true });
  try {
    fs.cpSync(appPath, target, { recursive: true });
  } catch (err) {
    const code = (err as NodeJS.ErrnoException).code;
    if (code !== "EACCES" && code !== "EPERM") die(`复制 .app 失败：${(err as Error).message}`);
    // /Applications 不可写（非 admin 用户）时退回 sudo
    log("当前用户无权直接写 /Applications，改用 sudo…");
    run("sudo", ["rm", "-rf", target]);
    run("sudo", copyAppArgs(appPath, target));
  }

  // 本地构建产物带隔离属性会被 Gatekeeper 直接拒绝启动
  spawnSync("xattr", ["-dr", "com.apple.quarantine", target], { stdio: "ignore" });
  log("安装完成：/Applications/Auroweave.app");

  if (noLaunch) {
    log("macOS：指定了 --no-launch，跳过应用拉起");
    return;
  }

  if (wasRunning) {
    log("macOS：检测到安装前应用处于运行状态，正在重新拉起…");
  } else {
    log("macOS：安装完成，正在后台拉起新安装的应用…");
  }
  launchInstalledApp(target);
}

function installLinux() {
  const wasRunning = isAppRunning();
  if (wasRunning) {
    log("Linux：检测到 Auroweave 正在运行，正在退出进程…");
    spawnSync("pkill", ["-f", APP_NAME.toLowerCase()], { stdio: "ignore" });
  } else {
    log("Linux：Auroweave 未在运行，直接安装…");
  }

  const deb = findArtifacts([".deb"]);
  if (deb.length > 0) {
    const file = newest(deb, "deb");
    log("Linux：安装 deb 包…");
    if (fs.existsSync("/usr/bin/apt-get")) {
      run("sudo", ["apt-get", "install", "-y", file]);
    } else {
      run("sudo", ["dpkg", "-i", file]);
      // deb 依赖可能缺失，交给 apt -f 修
      if (fs.existsSync("/usr/bin/apt-get")) run("sudo", ["apt-get", "install", "-f", "-y"]);
    }
    log("安装完成：deb");
  } else {
    const rpm = findArtifacts([".rpm"]);
    if (rpm.length > 0) {
      const file = newest(rpm, "rpm");
      log("Linux：安装 rpm 包…");
      run("sudo", ["rpm", "-i", "--force", file]);
      log("安装完成：rpm");
    } else {
      // 无包管理器产物时退到 AppImage：用户级安装，不碰系统目录
      const appimage = findArtifacts([".appimage"]);
      if (appimage.length === 0) die("未找到 deb / rpm / AppImage 产物，无法安装。");
      const file = newest(appimage, "AppImage");
      const binDir = path.join(os.homedir(), ".local", "bin");
      const dest = path.join(binDir, APP_NAME.toLowerCase());
      log(`Linux：安装 AppImage → ${dest}`);
      fs.mkdirSync(binDir, { recursive: true });
      fs.copyFileSync(file, dest);
      fs.chmodSync(dest, 0o755);
      log("安装完成：把该目录加入 PATH 后可直接用 `auroweave` 启动");
    }
  }

  if (noLaunch) {
    log("Linux：指定了 --no-launch，跳过应用拉起");
    return;
  }

  const bin = resolveInstalledExe() || path.join(os.homedir(), ".local", "bin", APP_NAME.toLowerCase());
  if (wasRunning) {
    log("Linux：检测到安装前应用处于运行状态，正在重新拉起…");
  } else {
    log("Linux：安装完成，正在后台拉起新安装的应用…");
  }
  launchInstalledApp(bin);
}

/** 递归统计目录占用（KB）。纯 JS 实现，跨平台；不可统计项跳过 */
function dirSizeKB(p: string): number {
  let bytes = 0;
  const walk = (dir: string) => {
    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      const full = path.join(dir, entry.name);
      try {
        if (entry.isDirectory()) walk(full);
        else if (entry.isFile()) bytes += fs.statSync(full).size;
      } catch {
        // 跳过不可统计项
      }
    }
  };
  walk(p);
  return Math.round(bytes / 1024);
}

function formatSize(kb: number): string {
  if (kb <= 0) return "未知大小";
  const units = ["K", "M", "G", "T"];
  let value = kb;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value.toFixed(1)}${units[i]}`;
}

/**
 * 安装成功后清理 `<target>/release`：release 构建缓存（deps / build / bundle 等）
 * 实测 2.5G+，装完即可弃；代价是下次 release 构建全量重编。
 * `--keep-release`（别名 `--no-clean`）保留。只删 cargo target 下的 release
 * 这一级，路径由 resolveTargetDir 拼出，不碰其他任何目录。
 */
function cleanReleaseDir() {
  if (keepRelease) {
    log("--keep-release / --no-clean：保留 release 构建缓存");
    return;
  }
  if (!cleanRelease) {
    log("未指定 --clean：保留 release 构建缓存（需要清理请加 --clean）");
    return;
  }
  const releaseDir = path.join(resolveTargetDir(), "release");
  if (!fs.existsSync(releaseDir)) {
    log("release 目录不存在，无需清理");
    return;
  }
  const sizeKB = dirSizeKB(releaseDir);
  log(`清理 release 构建缓存：${path.relative(ROOT, releaseDir)}（约 ${formatSize(sizeKB)}）…`);
  try {
    fs.rmSync(releaseDir, { recursive: true, force: true });
  } catch (err) {
    // 清理失败不该让整条命令以失败收场——安装毕竟已成功
    log(`⚠ release 清理失败：${(err as Error).message}`);
    return;
  }
  log(`已释放约 ${formatSize(sizeKB)}（下次 release 构建将全量重编；需要保留请加 --keep-release）`);
}

function main() {
  log(`平台：${process.platform} / ${process.arch}`);
  if (!skipBuild) buildApp();

  if (process.platform === "win32") installWindows();
  else if (process.platform === "darwin") installMac();
  else if (process.platform === "linux") installLinux();
  else die(`暂不支持的平台：${process.platform}`);

  cleanReleaseDir();
  log("全部完成 🎉");
}

main();
