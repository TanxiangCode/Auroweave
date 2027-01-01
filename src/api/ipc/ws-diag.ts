/**
 * WebSocket 长连接质量诊断与本机连接时间线 IPC 接口
 */
import { invokeWithTimeout } from "./client";
import type { ApiResponse } from "@/types";

export type WsDiagMode = "quick" | "long" | "self_test";

export type TimelineEventKind =
  | "kernel_lifecycle"
  | "network_change"
  | "group_switch"
  | "connection_cleanup"
  | "ws_diag_run";

export interface TimelineEvent {
  id: number;
  timestamp_ms: number;
  kernel_instance: number;
  kind: TimelineEventKind;
  group_tag?: string;
  from_node?: string;
  to_node?: string;
  cleanup_policy?: string;
  affected_connection_ids?: string[];
  detail: string;
}

export interface WsStageTimings {
  queued_ms?: number;
  local_tcp_ms?: number;
  connect_ack_ms?: number;
  connect_to_tls_ms?: number;
  ws_upgrade_ms?: number;
  first_data_ms?: number;
  last_io_ms?: number;
  total_ms: number;
  failed_stage?: string;
  completed_stages: string[];
}

export interface WsProbeOutcome {
  status: "ok" | "slow" | "failed" | "invalid" | "cancelled";
  invalid_reason?: string;
  http_status?: number;
  https_health_ok?: boolean;
  https_health_ms?: number;
  ws_upgraded: boolean;
  pong_matched: boolean;
  pong_ms?: number;
  echo_ok: boolean;
  echo_ms?: number;
  stream_received: number;
  stream_expected: number;
  stream_max_gap_ms?: number;
  stream_missing_seq: number;
  large_payload_ok?: boolean;
  close_code?: number;
  local_abnormal_close: boolean;
  timings: WsStageTimings;
  error?: string;
}

export interface WsLongBranchResult {
  branch: "silent" | "keepalive";
  survived: boolean;
  recovery_ok: boolean;
  recovery_ms?: number;
  non_silent_detected: boolean;
  unexpected_frames: number;
  pings_sent: number;
  pongs_matched: number;
  close_code?: number;
  local_abnormal_close: boolean;
  error?: string;
}

export interface WsLongConnResult {
  duration_secs: number;
  status: "ok" | "degraded" | "failed" | "invalid" | "cancelled";
  silent: WsLongBranchResult;
  keepalive: WsLongBranchResult;
  large_payload_ok?: boolean;
}

export interface WsNodeDiagReport {
  role: "current" | "backup" | "self_test";
  node_tag: string;
  group_tag?: string;
  quick?: WsProbeOutcome;
  long_conn?: WsLongConnResult;
}

export interface WsDiagnosisAdvice {
  severity: "ok" | "warn" | "error" | "info";
  title: string;
  detail: string;
}

export interface WsDiagReport {
  id: string;
  started_at_ms: number;
  finished_at_ms: number;
  mode: WsDiagMode;
  group_tag?: string;
  target_host: string;
  can_connect: "pass" | "slow" | "fail" | "unknown";
  can_interact: "pass" | "slow" | "fail" | "unknown";
  can_reuse: "pass" | "slow" | "fail" | "unknown";
  nodes: WsNodeDiagReport[];
  timeline_events: TimelineEvent[];
  diagnosis: WsDiagnosisAdvice[];
  verdict_summary: string;
}

export interface WsDiagRequest {
  mode: WsDiagMode;
  target_url?: string | null;
  group_tag?: string | null;
  current_node?: string | null;
  backup_node?: string | null;
  duration_secs?: number;
  include_large_payload?: boolean;
}

export async function getConnectionTimeline(
  minutes = 30
): Promise<ApiResponse<TimelineEvent[]>> {
  return invokeWithTimeout<ApiResponse<TimelineEvent[]>>(
    "diag_get_connection_timeline",
    { minutes },
    10000
  );
}

export async function runWsDiagnostic(
  request: WsDiagRequest
): Promise<ApiResponse<WsDiagReport>> {
  const timeoutMs =
    request.mode === "long"
      ? ((request.duration_secs ?? 90) + 45) * 1000
      : 35000;
  return invokeWithTimeout<ApiResponse<WsDiagReport>>(
    "diag_ws_run",
    { request },
    timeoutMs
  );
}

export async function cancelWsDiagnostic(): Promise<ApiResponse<boolean>> {
  return invokeWithTimeout<ApiResponse<boolean>>("diag_ws_cancel", {}, 5000);
}

export async function exportSanitizedWsReport(
  report: WsDiagReport
): Promise<ApiResponse<string>> {
  return invokeWithTimeout<ApiResponse<string>>(
    "diag_ws_export_sanitized",
    { report },
    10000
  );
}
