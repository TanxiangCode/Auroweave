/**
 * WebSocket 客户端封装 (兼容 Sing-box / ClashAPI 接口规范)
 * 作者: TanXiang
 */
import {
  WS_RECONNECT_DELAY_MS,
  WS_RECONNECT_MAX_DELAY_MS,
  WS_MAX_CONSECUTIVE_FAILURES,
} from "@/constants";
import type { TrafficSnapshot, Connection } from "@/types";
import { useSettingsStore } from "@/stores/settings.store";

export type WsConnectionStatus = "connecting" | "connected" | "disconnected" | "error";

interface WsClientOptions<T> {
  url: string | (() => string);
  onMessage: (data: T) => void;
  onStatusChange?: (status: WsConnectionStatus) => void;
}

class WsClient<T> {
  private ws: WebSocket | null = null;
  private retryCount = 0;
  private consecutiveFailures = 0;
  private consecutiveFailuresResetTime = 0;
  private lastMessageAt = 0;
  private connectStartedAt = 0;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private stopped = false;
  private resetTimer: ReturnType<typeof setInterval> | null = null;
  private readonly options: WsClientOptions<T>;

  constructor(options: WsClientOptions<T>) {
    this.options = options;
    // 启动定时器，每分钟检查并重置失败计数器（允许恢复尝试）
    // 重置后主动发起重连，确保 sing-box 启动后 WebSocket 能恢复连接
    this.resetTimer = setInterval(() => {
      if (this.consecutiveFailures > 0 && Date.now() - this.consecutiveFailuresResetTime > 60000) {
        console.warn("[WebSocket] 重置失败计数器:", this.consecutiveFailures, "-> 0");
        this.consecutiveFailures = 0;
        this.retryCount = 0;
        this.stopped = false;
        this.connect();
      }
    }, 60000);
  }

  connect(): void {
    if (this.stopped) return;

    // 清理旧连接：移除事件处理器并关闭，防止旧 onclose 触发多余的重连
    if (this.ws) {
      this.ws.onopen = null;
      this.ws.onmessage = null;
      this.ws.onclose = null;
      this.ws.onerror = null;
      this.ws.close();
      this.ws = null;
    }

    this.options.onStatusChange?.("connecting");

    try {
      const targetUrl = typeof this.options.url === "function" ? this.options.url() : this.options.url;
      this.connectStartedAt = Date.now();
      const ws = new WebSocket(targetUrl);
      this.ws = ws;

      ws.onopen = () => {
        if (this.ws !== ws) return; // 忽略旧连接事件
        this.retryCount = 0;
        this.consecutiveFailures = 0;
        this.connectStartedAt = Date.now();
        this.options.onStatusChange?.("connected");
      };

      ws.onmessage = (event: MessageEvent) => {
        if (this.ws !== ws) return; // 忽略旧连接事件
        this.lastMessageAt = Date.now();
        try {
          const raw = JSON.parse(event.data as string);
          this.options.onMessage(raw as T);
        } catch {
          // 忽略格式解析异常
        }
      };

      ws.onclose = () => {
        if (this.ws !== ws) return; // 忽略旧连接事件
        if (this.stopped) return;
        this.options.onStatusChange?.("disconnected");
        this.scheduleReconnect();
      };

      ws.onerror = () => {
        if (this.ws !== ws) return; // 忽略旧连接事件
        this.options.onStatusChange?.("error");
      };
    } catch {
      this.scheduleReconnect();
    }
  }

  disconnect(): void {
    this.stopped = true;
    if (this.retryTimer) clearTimeout(this.retryTimer);
    if (this.resetTimer) {
      clearInterval(this.resetTimer);
      this.resetTimer = null; // 必须置空，resume() 依据此字段重建定时器，否则永久失活
    }
    // 移除事件处理器后关闭，防止异步 onclose 在 stopped 被重置后触发多余重连
    if (this.ws) {
      this.ws.onopen = null;
      this.ws.onmessage = null;
      this.ws.onclose = null;
      this.ws.onerror = null;
      this.ws.close();
      this.ws = null;
    }
    this.consecutiveFailures = 0;
  }

  resume(): void {
    this.stopped = false;
    this.consecutiveFailures = 0;
    this.retryCount = 0;
    // 重建 disconnect() 中被清除的 resetTimer，确保后续失败后仍能自动恢复
    if (!this.resetTimer) {
      this.resetTimer = setInterval(() => {
        if (this.consecutiveFailures > 0 && Date.now() - this.consecutiveFailuresResetTime > 60000) {
          console.warn("[WebSocket] 重置失败计数器:", this.consecutiveFailures, "-> 0");
          this.consecutiveFailures = 0;
          this.retryCount = 0;
          this.stopped = false;
          this.connect();
        }
      }, 60000);
    }
    if (!this.ws || this.ws.readyState === WebSocket.CLOSED || this.ws.readyState === WebSocket.CLOSING) {
      this.connect();
    }
  }

  /**
   * 确保连接处于活跃状态：除已停止/已关闭外，若指定了 staleMs 且超过该时长未收到任何消息
   * （典型场景：内核重启后 WebView2 残留半开 OPEN 或卡死 CONNECTING 套接字），主动重建连接。
   */
  ensureAlive(staleMs?: number): void {
    if (this.stopped || !this.ws || this.ws.readyState === WebSocket.CLOSED || this.ws.readyState === WebSocket.CLOSING) {
      this.resume();
      return;
    }
    if (staleMs && staleMs > 0) {
      const now = Date.now();
      const lastActivity = Math.max(this.lastMessageAt, this.connectStartedAt);
      if (lastActivity > 0 && now - lastActivity > staleMs) {
        this.stopped = false;
        this.consecutiveFailures = 0;
        this.retryCount = 0;
        this.connect();
      }
    }
  }

  private scheduleReconnect(): void {
    if (this.stopped) return;
    // 超过最大连续失败次数后停止重连，避免无限重连耗尽资源
    if (this.consecutiveFailures >= WS_MAX_CONSECUTIVE_FAILURES) {
      this.stopped = true;
      this.options.onStatusChange?.("error");
      return;
    }
    const delay = Math.min(
      WS_RECONNECT_DELAY_MS * Math.pow(1.5, Math.min(this.retryCount, 10)),
      WS_RECONNECT_MAX_DELAY_MS
    );
    this.retryCount++;
    this.consecutiveFailures++;
    this.consecutiveFailuresResetTime = Date.now();
    if (this.retryTimer) clearTimeout(this.retryTimer);
    this.retryTimer = setTimeout(() => {
      this.connect();
    }, delay);
  }
}

// ------------------------------------------------------------
// ClashAPI secret 管理（sing-box WS 通过 ?token= 查询参数鉴权，
// 浏览器 WebSocket 无法设置 Authorization Header）
// ------------------------------------------------------------
import { invoke } from "@tauri-apps/api/core";

let cachedSecret: string | null = null;
let secretPromise: Promise<string> | null = null;

/** 获取 ClashAPI secret（带内存缓存，并发调用共享同一 Promise） */
export function ensureClashSecret(): Promise<string> {
  if (cachedSecret !== null) return Promise.resolve(cachedSecret);
  if (!secretPromise) {
    secretPromise = invoke<{ success: boolean; data?: string; error?: string }>(
      "core_get_clash_secret"
    )
      .then((res) => {
        // 只缓存真值：旧实现在 success=false/无 data 时写 cachedSecret = ""，
        // 而 `cachedSecret !== null` 的判断让空串永久短路后续重试。
        if (res?.success && res.data) cachedSecret = res.data;
        return cachedSecret ?? "";
      })
      .catch(() => {
        // 后端未就绪或 IPC 失败：保持 null（未缓存态），下次连接再试。
        // 旧实现此处写 cachedSecret = ""——注释说"不缓存"实际缓存了空串，
        // 而 cachedSecret !== null 的判断会让空串永久短路后续重试。
        // 后端 secret 恒非空（UUID），启动早期一次失败 = 三条 WS 永久裸连，
        // clash_api 启用鉴权后全部 401。
        return "";
      })
      .finally(() => {
        secretPromise = null;
      });
  }
  return secretPromise;
}

// 模块加载时 fire-and-forget 预热缓存，确保首个 WS 连接大概率已带 token
if (typeof window !== "undefined") {
  void ensureClashSecret();
}

// ------------------------------------------------------------
// 动态获取最新的 WebSocket URL，以在设置端口变化时生效
// token 参数：clash_api 启用 secret 后浏览器 WS 只能靠 ?token= 鉴权
// secret 未就绪时退化为无 token 连接（依赖模块加载时的预热尽快补齐）
// extraParams：端点附加查询参数（如 /logs 的 level）
// ------------------------------------------------------------
function getDynamicWsUrl(path: string, extraParams: Record<string, string> = {}): string {
  const baseUrl = (() => {
    try {
      const store = useSettingsStore();
      const port = store.settings.clash_api_port || 9090;
      return `ws://127.0.0.1:${port}`;
    } catch {
      // 降级兜底
      return `ws://127.0.0.1:9090`;
    }
  })();
  const params = new URLSearchParams(extraParams);
  if (cachedSecret) {
    params.set("token", cachedSecret);
  } else {
    // secret 未就绪：本次连接不带 token（大概率 401 断开），但必须在此触发一次
    // 补齐——旧实现只有模块加载那一次预热，预热失败后 cachedSecret 恒为 null，
    // 后续每次重连都裸着出去，401 症状永不消除。WsClient 退避重连会在下一次
    // 取 URL 时读到已填好的 token。
    void ensureClashSecret();
  }
  const qs = params.toString();
  return qs ? `${baseUrl}${path}?${qs}` : `${baseUrl}${path}`;
}

// ------------------------------------------------------------
// 单例管理
// ------------------------------------------------------------
type TrafficCallback = (data: TrafficSnapshot) => void;
type ConnectionsCallback = (data: {
  connections: Connection[];
  downloadTotal?: number;
  uploadTotal?: number;
}) => void;
type LogCallback = (line: string) => void;

let trafficCallbacks: TrafficCallback[] = [];
let connectionsCallbacks: ConnectionsCallback[] = [];
let logCallbacks: LogCallback[] = [];

let trafficClient: WsClient<any> | null = null;
let connectionsClient: WsClient<{ connections: Connection[] }> | null = null;
let logClient: WsClient<{ type: string; payload: string }> | null = null;

// 初始为 false：应用启动时代理核心尚未确认激活，避免页面可见性恢复触发无谓重连；
// 只有 setProxyActiveStatus(true) 之后再启用 visibilitychange 自动恢复
let isProxyActive = false;

if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && isProxyActive) {
      ensureAliveAll();
    }
  });
}

/** 供前端状态机同步当前代理核心是否激活 */
export function setProxyActiveStatus(active: boolean) {
  isProxyActive = active;
  if (active) {
    // 代理开启时主动唤醒与恢复 WebSocket 数据流（含半开僵尸连接自愈）
    ensureAliveAll();
  } else {
    // 代理关闭时主动断开三条 WS：旧实现只推托盘 0 速——三条通道各自跑满
    // 15 次重连熔断，再被 60s 复活计时周期性唤醒，内核停止后永久空转
    //（log 通道还以 trace 级别全量接收，纯耗 CPU）。disconnect 同时重置
    // 熔断状态，下次 setProxyActiveStatus(true) 的 resume 会干净重连。
    disconnectAll();
    invoke("tray_update_traffic", {
      up: 0,
      down: 0,
      active: false,
    }).catch(() => {});
  }
}

export function subscribeTraffic(cb: TrafficCallback): () => void {
  trafficCallbacks.push(cb);
  if (!trafficClient) {
    trafficClient = new WsClient<any>({
      url: () => getDynamicWsUrl("/traffic"),
      onMessage: (raw) => {
        // 兼容 Sing-box 的 { up: number, down: number } 与标准的 TrafficSnapshot 格式
        const snapshot: TrafficSnapshot = {
          download_speed: raw.down ?? raw.download_speed ?? 0,
          upload_speed: raw.up ?? raw.upload_speed ?? 0,
          total_download: raw.total_download ?? 0,
          total_upload: raw.total_upload ?? 0,
          active_connections: raw.active_connections ?? 0,
        };
        trafficCallbacks.forEach((fn) => fn(snapshot));
      },
    });
    trafficClient.connect();
  } else {
    // 客户端已存在时检查是否因内核重启/熔断陷入断流，立即拉活
    trafficClient.ensureAlive(8000);
  }
  return () => {
    trafficCallbacks = trafficCallbacks.filter((fn) => fn !== cb);
  };
}



/** 连接瞬时速率跟踪器：记录上一采样点的字节与时间戳，用于计算 delta 速率 */
const connSpeedTracker = new Map<string, { upload: number; download: number; timestamp: number }>();

export function subscribeConnections(cb: ConnectionsCallback): () => void {
  connectionsCallbacks.push(cb);
  if (!connectionsClient) {
    connectionsClient = new WsClient({
      url: () => getDynamicWsUrl("/connections"),
      onMessage: (data: any) => {
        const rawConns = data.connections || [];
        const currentConnIds = new Set<string>();
        const now = Date.now();

        // 归一化转换 Clash / Sing-box 的原始 Connection 数据结构，匹配前端 interface Connection 定义
        const normalizedConns = rawConns.map((conn: any) => {
          const metadata = conn.metadata || {};
          const chains: string[] = Array.isArray(conn.chains) ? conn.chains : [];
          const destHost = metadata.host || metadata.destinationIP || "未知主机";
          const destPort = parseInt(metadata.destinationPort) || 0;
          const outboundNode = chains[chains.length - 1] || conn.outbound || "direct";

          const processName = metadata.process || conn.process || "";
          const processPath = metadata.processPath || conn.processPath || "";
          const sourceIP = metadata.sourceIP || "";
          const sourcePort = parseInt(metadata.sourcePort) || 0;
          const destinationIP = metadata.destinationIP || "";
          const network = metadata.network || "tcp";
          const connType = metadata.type || "";
          const rule = conn.rule || "Match";
          const rulePayload = conn.rulePayload || "";
          const connId = String(conn.id);
          currentConnIds.add(connId);

          const upload_bytes = Number(conn.upload || 0);
          const download_bytes = Number(conn.download || 0);

          let upload_speed = Number(conn.curUploadSpeed || conn.uploadSpeed || 0);
          let download_speed = Number(conn.curDownloadSpeed || conn.downloadSpeed || 0);

          // 若内核未直接下发瞬时速率字段，通过前后采样点字节增量与时间差计算 (Bytes/s)
          if (!upload_speed && !download_speed) {
            const prev = connSpeedTracker.get(connId);
            if (prev) {
              const dt = (now - prev.timestamp) / 1000;
              if (dt >= 0.3) {
                upload_speed = Math.max(0, Math.round((upload_bytes - prev.upload) / dt));
                download_speed = Math.max(0, Math.round((download_bytes - prev.download) / dt));
                connSpeedTracker.set(connId, { upload: upload_bytes, download: download_bytes, timestamp: now });
              }
            } else {
              connSpeedTracker.set(connId, { upload: upload_bytes, download: download_bytes, timestamp: now });
            }
          } else {
            connSpeedTracker.set(connId, { upload: upload_bytes, download: download_bytes, timestamp: now });
          }

          const dnsMode = metadata.dnsMode || "";

          return {
            id: connId,
            process: processName,
            processPath,
            sourceIP,
            sourcePort,
            destination: destHost,
            destinationIP,
            port: destPort,
            network,
            type: connType,
            outbound: outboundNode,
            chains,
            rule,
            rulePayload,
            upload_bytes,
            download_bytes,
            upload_speed,
            download_speed,
            start: conn.start ? new Date(conn.start).getTime() : Date.now(),
            dnsMode,
          } as Connection;
        });

        // 定期清理已关闭连接的跟踪缓存，防止内存泄漏
        if (connSpeedTracker.size > 2000) {
          for (const id of connSpeedTracker.keys()) {
            if (!currentConnIds.has(id)) {
              connSpeedTracker.delete(id);
            }
          }
        }


        const downloadTotal = Number(data.downloadTotal || 0);
        const uploadTotal = Number(data.uploadTotal || 0);

        connectionsCallbacks.forEach((fn) =>
          fn({
            connections: normalizedConns,
            downloadTotal,
            uploadTotal,
          })
        );
      },
    });
    connectionsClient.connect();
  } else {
    // 安全审计等页面重新订阅时，若全局连接流曾断流/半开，立即拉活
    connectionsClient.ensureAlive(8000);
  }
  return () => {
    connectionsCallbacks = connectionsCallbacks.filter((fn) => fn !== cb);
  };
}

export function subscribeLog(cb: LogCallback): () => void {
  logCallbacks.push(cb);
  if (!logClient) {
    logClient = new WsClient({
      // level=trace：sing-box 仅下发 ≤level 的日志，默认 info 会漏掉
      // WARN/ERROR/FATAL（Level 数值越大级别越高），raw 日志视图必须取全量
      url: () => getDynamicWsUrl("/logs", { level: "trace" }),
      onMessage: (data) => logCallbacks.forEach((fn) => fn(`${data.type.toUpperCase()} ${data.payload}`)),
    });
    logClient.connect();
  } else {
    logClient.ensureAlive();
  }
  return () => {
    logCallbacks = logCallbacks.filter((fn) => fn !== cb);
  };
}

export function disconnectAll(): void {
  trafficClient?.disconnect();
  connectionsClient?.disconnect();
  logClient?.disconnect();
}

export function resumeAll(): void {
  trafficClient?.resume();
  connectionsClient?.resume();
  logClient?.resume();
}

/** 检查三条通道存活性：/traffic 与 /connections 每秒推帧，超过 8s 无帧即视作半开僵尸重连 */
export function ensureAliveAll(): void {
  trafficClient?.ensureAlive(8000);
  connectionsClient?.ensureAlive(8000);
  logClient?.ensureAlive();
}

export function reconnectAll(): void {
  trafficClient?.disconnect();
  connectionsClient?.disconnect();
  logClient?.disconnect();

  trafficClient?.resume();
  connectionsClient?.resume();
  logClient?.resume();
}
