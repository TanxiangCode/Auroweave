<script setup lang="ts">
/**
 * 中央能量核 — 多维声波光弦（WebGL GLSL 光学干涉 + 悬浮通透等大上下行 HUD）
 * 作者: TanXiang
 *
 * 采用零依赖原生 WebGL1 片段着色器渲染 6 道相位交错的激光丝绸波，
 * 交叉处自然迸发 HDR 焦散高光；支持规则 / 全局 / 直连三套色板平滑过渡、
 * 实时网速驱动律动、深浅主题自适应、鼠标 3D 视差以及 KeepAlive / 后台自动暂停。
 */
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue";
import { useReducedMotion } from "@/composables/useReducedMotion";
import { useWindowVisibility } from "@/composables/useWindowVisibility";
import IdleTipsPanel from "./IdleTipsPanel.vue";

const props = withDefaults(
  defineProps<{
    proxyActive: boolean;
    coreStarting?: boolean;
    proxyMode: string;
    downloadSpeed?: number;
    uploadSpeed?: number;
    /** 兼容保留字段 */
    rotationDeg?: number;
  }>(),
  {
    proxyActive: false,
    coreStarting: false,
    proxyMode: "rule",
    downloadSpeed: 0,
    uploadSpeed: 0,
    rotationDeg: 0,
  }
);

const emit = defineEmits<{
  toggle: [];
}>();

interface ModePalette {
  label: string;
  accentCss: string;
  glowCss: string;
  colorA: [number, number, number];
  colorB: [number, number, number];
  colorC: [number, number, number];
}

const MODE_PALETTES: Record<string, ModePalette> = {
  rule: {
    label: "RULE",
    accentCss: "#00f2fe",
    glowCss: "rgba(0, 242, 254, 0.36)",
    colorA: [0.0, 0.949, 0.996],
    colorB: [0.31, 0.675, 0.996],
    colorC: [0.506, 0.549, 0.973],
  },
  global: {
    label: "GLOBAL",
    accentCss: "#f093fb",
    glowCss: "rgba(240, 147, 251, 0.38)",
    colorA: [0.941, 0.576, 0.984],
    colorB: [0.961, 0.341, 0.424],
    colorC: [0.984, 0.573, 0.235],
  },
  direct: {
    label: "DIRECT",
    accentCss: "#43e97b",
    glowCss: "rgba(67, 233, 123, 0.36)",
    colorA: [0.263, 0.914, 0.482],
    colorB: [0.22, 0.976, 0.843],
    colorC: [0.22, 0.741, 0.973],
  },
};

const IDLE_COLOR_A: [number, number, number] = [0.58, 0.64, 0.74];
const IDLE_COLOR_B: [number, number, number] = [0.42, 0.48, 0.58];
const IDLE_COLOR_C: [number, number, number] = [0.35, 0.41, 0.52];

const activePalette = computed<ModePalette>(() => {
  if (props.coreStarting) return MODE_PALETTES.rule;
  return MODE_PALETTES[props.proxyMode] || MODE_PALETTES.rule;
});

/** 将字节/秒拆分为等宽数值与单位（1024 进制，1 位小数，保证上下行排版工整不抖动） */
function splitSpeedParts(bytesPerSec: number): { value: string; unit: string } {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) {
    return { value: "0.0", unit: "KB/s" };
  }
  const kb = bytesPerSec / 1024;
  if (kb < 1024) {
    return { value: kb.toFixed(1), unit: "KB/s" };
  }
  const mb = kb / 1024;
  if (mb < 1024) {
    return { value: mb.toFixed(1), unit: "MB/s" };
  }
  return { value: (mb / 1024).toFixed(2), unit: "GB/s" };
}

const downParts = computed(() => splitSpeedParts(props.downloadSpeed));
const upParts = computed(() => splitSpeedParts(props.uploadSpeed));

// === WebGL 着色器源码（与预览版方案 02 多维声波光弦保持完全一致的光学干涉算法） ===
const VERTEX_SHADER_SRC = `
  attribute vec2 aPos;
  varying vec2 vUv;
  void main() {
    vUv = aPos * 0.5 + 0.5;
    gl_Position = vec4(aPos, 0.0, 1.0);
  }
`;

const FRAGMENT_SHADER_SRC = `
  precision highp float;
  uniform float uTime;
  uniform float uIntensity;
  uniform float uLightMode;
  uniform vec3 uColorA;
  uniform vec3 uColorB;
  uniform vec3 uColorC;
  varying vec2 vUv;

  vec3 filmicTanh(vec3 x) {
    vec3 e = exp(2.0 * clamp(x, -8.0, 8.0));
    return (e - 1.0) / (e + 1.0);
  }

  void main() {
    vec2 p = (vUv - 0.5) * 1.92;
    float r = length(p);
    float a = atan(p.y, p.x);

    vec3 acc = vec3(0.0);
    for (int i = 0; i < 6; i++) {
      float fi = float(i);
      float freq = 2.0 + mod(fi, 3.0);
      float dir = (mod(fi, 2.0) < 0.5) ? 1.0 : -1.0;
      float speed = (0.75 + fi * 0.16) * dir;
      float phase = fi * 1.0472;

      float ampScale = 0.55 + 0.45 * uIntensity;
      float wave = (sin(a * freq + uTime * speed + phase) * 0.048
                  + cos(a * (freq + 1.0) - uTime * speed * 0.7 + phase) * 0.022) * ampScale;
      float ringR = 0.66 + wave;

      float shimmer = 0.45 + 0.55 * pow(0.5 + 0.5 * sin(a - uTime * (0.9 + fi * 0.12) * dir + phase), 2.0);
      float dist = abs(r - ringR);
      float glow = (0.0058 / (dist + 0.0042)) * shimmer;

      vec3 strandCol = mix(uColorA, uColorB, fi / 5.0);
      if (i == 4 || i == 5) strandCol = mix(strandCol, uColorC, 0.45);
      acc += strandCol * glow * (0.14 + 0.22 * uIntensity);
    }

    float softHalo = exp(-pow((r - 0.66) * 5.0, 2.0)) * (0.07 + 0.17 * uIntensity);
    acc += mix(uColorB, uColorA, 0.5 + 0.5 * sin(a - uTime * 0.6)) * softHalo;

    float edgeFade = smoothstep(0.96, 0.78, r);
    acc *= edgeFade;

    vec3 mapped = filmicTanh(acc * 1.15);
    float lum = max(mapped.r, max(mapped.g, mapped.b));
    float alpha = clamp(lum * 1.24, 0.0, 0.98) * edgeFade;

    if (uLightMode > 0.5) {
      mapped = mix(mapped, mix(uColorB, uColorA, 0.5) * 0.72, 0.28);
    }
    gl_FragColor = vec4(mapped, alpha);
  }
`;

// === WebGL 运行时与视差状态 ===
const { shouldReduceMotion } = useReducedMotion();
const { isWindowVisible } = useWindowVisibility();

const canvasHostRef = ref<HTMLDivElement | null>(null);
const coreStageRef = ref<HTMLDivElement | null>(null);
const stage3dRef = ref<HTMLDivElement | null>(null);
const webglReady = ref(false);

/** 限制装饰性 WebGL 光环为 30 FPS，避免高刷屏 120/144 FPS 满速刷 GPU/IPC 管道 */
const TARGET_FRAME_INTERVAL_MS = 1000 / 30;
/** WebView2 / WKWebView GPU 进程重启或系统休眠唤醒后的 WebGL 自动重建上限 */
const MAX_RECOVERY_ATTEMPTS = 4;

let activeCanvas: HTMLCanvasElement | null = null;
let gl: WebGLRenderingContext | null = null;
let program: WebGLProgram | null = null;
let vertexBuf: WebGLBuffer | null = null;
let recoveryTimer: ReturnType<typeof setTimeout> | null = null;
let recoveryAttempts = 0;
let uTimeLoc: WebGLUniformLocation | null = null;
let uIntensityLoc: WebGLUniformLocation | null = null;
let uLightModeLoc: WebGLUniformLocation | null = null;
let uColorALoc: WebGLUniformLocation | null = null;
let uColorBLoc: WebGLUniformLocation | null = null;
let uColorCLoc: WebGLUniformLocation | null = null;

let rafId = 0;
let isComponentActive = true;
let isLightTheme = false;
let themeObserver: MutationObserver | null = null;

let prevTime = 0;
let lastDrawTime = 0;
let shaderTime = 0;
let curIntensity = 0.22;
const curA: [number, number, number] = [0, 0.949, 0.996];
const curB: [number, number, number] = [0.31, 0.675, 0.996];
const curC: [number, number, number] = [0.506, 0.549, 0.973];

let targetTiltX = 0;
let targetTiltY = 0;
let curTiltX = 0;
let curTiltY = 0;

function readIsLightTheme(): boolean {
  if (typeof document === "undefined") return false;
  return document.documentElement.getAttribute("data-theme") === "light";
}

function compileShader(ctx: WebGLRenderingContext, type: number, src: string): WebGLShader | null {
  const sh = ctx.createShader(type);
  if (!sh) return null;
  ctx.shaderSource(sh, src);
  ctx.compileShader(sh);
  if (!ctx.getShaderParameter(sh, ctx.COMPILE_STATUS)) {
    ctx.deleteShader(sh);
    return null;
  }
  return sh;
}

function clearRecoveryTimer() {
  if (recoveryTimer) {
    clearTimeout(recoveryTimer);
    recoveryTimer = null;
  }
}

function disposeWebGL(removeCanvas = false) {
  if (gl) {
    try {
      if (!gl.isContextLost()) {
        if (vertexBuf) gl.deleteBuffer(vertexBuf);
        if (program) gl.deleteProgram(program);
      }
    } catch {
      // 忽略已丢失上下文的清理异常
    }
  }
  gl = null;
  program = null;
  vertexBuf = null;
  uTimeLoc = null;
  uIntensityLoc = null;
  uLightModeLoc = null;
  uColorALoc = null;
  uColorBLoc = null;
  uColorCLoc = null;

  if (removeCanvas && activeCanvas) {
    activeCanvas.removeEventListener("webglcontextlost", handleContextLost);
    activeCanvas.removeEventListener("webglcontextrestored", handleContextRestored);
    activeCanvas.remove();
    activeCanvas = null;
  }
}

function createFreshCanvas(): HTMLCanvasElement | null {
  const host = canvasHostRef.value;
  if (!host) return null;
  disposeWebGL(true);
  const canvas = document.createElement("canvas");
  canvas.style.width = "100%";
  canvas.style.height = "100%";
  canvas.style.display = "block";
  canvas.style.pointerEvents = "none";
  canvas.setAttribute("aria-hidden", "true");
  canvas.addEventListener("webglcontextlost", handleContextLost, false);
  canvas.addEventListener("webglcontextrestored", handleContextRestored, false);
  host.appendChild(canvas);
  activeCanvas = canvas;
  return canvas;
}

function initWebGL(recreateCanvas = false): boolean {
  const canvas = recreateCanvas || !activeCanvas ? createFreshCanvas() : activeCanvas;
  if (!canvas) return false;
  const ctx = canvas.getContext("webgl", {
    alpha: true,
    // 全屏解析式片段着色器无多边形锯齿，关闭 MSAA 可降低 Windows ANGLE/D3D11 显存与上下文丢失概率
    antialias: false,
    premultipliedAlpha: false,
    powerPreference: "low-power",
  });
  if (!ctx || ctx.isContextLost()) {
    webglReady.value = false;
    return false;
  }

  const vs = compileShader(ctx, ctx.VERTEX_SHADER, VERTEX_SHADER_SRC);
  const fs = compileShader(ctx, ctx.FRAGMENT_SHADER, FRAGMENT_SHADER_SRC);
  if (!vs || !fs) {
    webglReady.value = false;
    return false;
  }

  const prog = ctx.createProgram();
  if (!prog) {
    ctx.deleteShader(vs);
    ctx.deleteShader(fs);
    webglReady.value = false;
    return false;
  }
  ctx.attachShader(prog, vs);
  ctx.attachShader(prog, fs);
  ctx.linkProgram(prog);
  ctx.deleteShader(vs);
  ctx.deleteShader(fs);
  if (!ctx.getProgramParameter(prog, ctx.LINK_STATUS)) {
    ctx.deleteProgram(prog);
    webglReady.value = false;
    return false;
  }

  const buf = ctx.createBuffer();
  if (!buf) {
    ctx.deleteProgram(prog);
    webglReady.value = false;
    return false;
  }
  ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
  ctx.bufferData(
    ctx.ARRAY_BUFFER,
    new Float32Array([-1, -1, 1, -1, -1, 1, -1, 1, 1, -1, 1, 1]),
    ctx.STATIC_DRAW
  );

  const aPosLoc = ctx.getAttribLocation(prog, "aPos");
  ctx.enableVertexAttribArray(aPosLoc);
  ctx.vertexAttribPointer(aPosLoc, 2, ctx.FLOAT, false, 0, 0);

  gl = ctx;
  program = prog;
  vertexBuf = buf;
  uTimeLoc = ctx.getUniformLocation(prog, "uTime");
  uIntensityLoc = ctx.getUniformLocation(prog, "uIntensity");
  uLightModeLoc = ctx.getUniformLocation(prog, "uLightMode");
  uColorALoc = ctx.getUniformLocation(prog, "uColorA");
  uColorBLoc = ctx.getUniformLocation(prog, "uColorB");
  uColorCLoc = ctx.getUniformLocation(prog, "uColorC");

  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const size = 340;
  canvas.width = Math.round(size * dpr);
  canvas.height = Math.round(size * dpr);
  ctx.viewport(0, 0, canvas.width, canvas.height);
  ctx.clearColor(0, 0, 0, 0);

  // 先绘制首帧再显示画布，避免切回时闪白；若首帧即丢失则保持隐藏走降级光环
  drawWebGLFrame();
  if (!gl || gl.isContextLost()) {
    webglReady.value = false;
    return false;
  }
  webglReady.value = true;
  return true;
}

function handleContextLost(e?: Event) {
  e?.preventDefault();
  stopLoop();
  // 立即隐藏并移除已崩溃的 WebGL 画布，避免 WKWebView 显示白色哭脸占位框
  webglReady.value = false;
  disposeWebGL(true);
  scheduleRecovery();
}

function handleContextRestored() {
  clearRecoveryTimer();
  if (initWebGL(false)) {
    recoveryAttempts = 0;
    startLoop();
  }
}

function scheduleRecovery() {
  clearRecoveryTimer();
  if (recoveryAttempts >= MAX_RECOVERY_ATTEMPTS) return;
  if (!isComponentActive || !isWindowVisible.value || document.hidden) return;
  recoveryAttempts += 1;
  const delayMs = 350 * recoveryAttempts;
  recoveryTimer = setTimeout(() => {
    recoveryTimer = null;
    if (!isComponentActive || !isWindowVisible.value || document.hidden) return;
    if (initWebGL(true)) {
      recoveryAttempts = 0;
      startLoop();
    } else {
      scheduleRecovery();
    }
  }, delayMs);
}

function ensureWebGLHealthy() {
  if (!isComponentActive || !isWindowVisible.value || document.hidden) return;
  if (!webglReady.value || !gl || gl.isContextLost()) {
    clearRecoveryTimer();
    recoveryAttempts = 0;
    if (initWebGL(true)) {
      startLoop();
    } else {
      scheduleRecovery();
    }
  }
}

function lerpVec3(cur: [number, number, number], target: [number, number, number], t: number) {
  cur[0] += (target[0] - cur[0]) * t;
  cur[1] += (target[1] - cur[1]) * t;
  cur[2] += (target[2] - cur[2]) * t;
}

function drawWebGLFrame() {
  if (!gl || !program) return;
  if (gl.isContextLost()) {
    handleContextLost();
    return;
  }
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.useProgram(program);
  gl.uniform1f(uTimeLoc, shaderTime);
  gl.uniform1f(uIntensityLoc, curIntensity);
  gl.uniform1f(uLightModeLoc, isLightTheme ? 1.0 : 0.0);
  gl.uniform3f(uColorALoc, curA[0], curA[1], curA[2]);
  gl.uniform3f(uColorBLoc, curB[0], curB[1], curB[2]);
  gl.uniform3f(uColorCLoc, curC[0], curC[1], curC[2]);
  gl.drawArrays(gl.TRIANGLES, 0, 6);
}

/** 性能模式 / 减弱动效时同步当前状态并仅绘制 1 帧静态画面 */
function drawStaticFrame() {
  const pal = activePalette.value;
  if (props.proxyActive || props.coreStarting) {
    curA.splice(0, 3, ...pal.colorA);
    curB.splice(0, 3, ...pal.colorB);
    curC.splice(0, 3, ...pal.colorC);
    curIntensity = 0.82;
  } else {
    curA.splice(0, 3, ...IDLE_COLOR_A);
    curB.splice(0, 3, ...IDLE_COLOR_B);
    curC.splice(0, 3, ...IDLE_COLOR_C);
    curIntensity = 0.24;
  }
  if (stage3dRef.value) {
    stage3dRef.value.style.transform = "";
  }
  drawWebGLFrame();
}

function canRunLoop(): boolean {
  return isComponentActive && isWindowVisible.value && !document.hidden && !shouldReduceMotion.value;
}

function renderFrame(now: number) {
  if (!canRunLoop()) {
    rafId = 0;
    return;
  }
  rafId = requestAnimationFrame(renderFrame);

  // 30 FPS 节流：减少 WebGL 命令缓冲跨进程 IPC 与 GPU 占用
  if (lastDrawTime && now - lastDrawTime < TARGET_FRAME_INTERVAL_MS) {
    return;
  }
  lastDrawTime = now;

  const dt = prevTime ? Math.min((now - prevTime) / 1000, 0.08) : 0.033;
  prevTime = now;

  const isActive = props.proxyActive;
  const isStarting = props.coreStarting;
  const totalMbps = ((props.downloadSpeed || 0) + (props.uploadSpeed || 0)) / (1024 * 1024);
  const speedNorm = Math.min(1, Math.log1p(Math.max(0, totalMbps)) / Math.log1p(80));

  const targetInt = isActive ? 0.78 + speedNorm * 0.34 : isStarting ? 0.88 : 0.24;
  curIntensity += (targetInt - curIntensity) * Math.min(1, dt * 5.5);

  const flowSpeed = isActive ? 0.95 + speedNorm * 1.15 : isStarting ? 1.65 : 0.32;
  shaderTime += dt * flowSpeed;

  const pal = activePalette.value;
  const tgtA = isActive || isStarting ? pal.colorA : IDLE_COLOR_A;
  const tgtB = isActive || isStarting ? pal.colorB : IDLE_COLOR_B;
  const tgtC = isActive || isStarting ? pal.colorC : IDLE_COLOR_C;
  const colorStep = Math.min(1, dt * 5.0);
  lerpVec3(curA, tgtA, colorStep);
  lerpVec3(curB, tgtB, colorStep);
  lerpVec3(curC, tgtC, colorStep);

  // 平滑 3D 视差倾斜：直接操作 DOM style 且仅在倾角变化时写入，避免每帧触发 Vue 响应式更新
  const dx = targetTiltX - curTiltX;
  const dy = targetTiltY - curTiltY;
  if (Math.abs(dx) > 0.01 || Math.abs(dy) > 0.01) {
    curTiltX += dx * Math.min(1, dt * 6.5);
    curTiltY += dy * Math.min(1, dt * 6.5);
    if (stage3dRef.value) {
      stage3dRef.value.style.transform = `rotateX(${curTiltX.toFixed(2)}deg) rotateY(${curTiltY.toFixed(2)}deg)`;
    }
  } else if (curTiltX !== targetTiltX || curTiltY !== targetTiltY) {
    curTiltX = targetTiltX;
    curTiltY = targetTiltY;
    if (stage3dRef.value) {
      stage3dRef.value.style.transform =
        curTiltX === 0 && curTiltY === 0
          ? ""
          : `rotateX(${curTiltX.toFixed(2)}deg) rotateY(${curTiltY.toFixed(2)}deg)`;
    }
  }

  drawWebGLFrame();
}

function startLoop() {
  if (shouldReduceMotion.value) {
    stopLoop();
    if (isComponentActive && isWindowVisible.value) {
      drawStaticFrame();
    }
    return;
  }
  if (rafId || !canRunLoop()) return;
  prevTime = performance.now();
  lastDrawTime = 0;
  rafId = requestAnimationFrame(renderFrame);
}

function stopLoop() {
  if (rafId) {
    cancelAnimationFrame(rafId);
    rafId = 0;
  }
}

function handlePointerMove(e: MouseEvent) {
  if (!canRunLoop()) return;
  const el = coreStageRef.value;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  const cx = rect.left + rect.width / 2;
  const cy = rect.top + rect.height / 2;
  const nx = Math.max(-1, Math.min(1, (e.clientX - cx) / (window.innerWidth * 0.45)));
  const ny = Math.max(-1, Math.min(1, (e.clientY - cy) / (window.innerHeight * 0.45)));
  targetTiltY = nx * 9;
  targetTiltX = -ny * 9;
}

function handlePointerLeave() {
  targetTiltX = 0;
  targetTiltY = 0;
}

watch([isWindowVisible, shouldReduceMotion], ([visible, reduced]) => {
  if (!visible) {
    stopLoop();
    clearRecoveryTimer();
    return;
  }
  if (isComponentActive) {
    ensureWebGLHealthy();
  }
  if (reduced) {
    stopLoop();
    if (isComponentActive) {
      drawStaticFrame();
    }
  } else if (isComponentActive) {
    startLoop();
  }
});

watch(
  () => [props.proxyActive, props.coreStarting, props.proxyMode],
  () => {
    if (shouldReduceMotion.value && isComponentActive && isWindowVisible.value) {
      drawStaticFrame();
    }
  }
);

onMounted(() => {
  isLightTheme = readIsLightTheme();
  const pal = activePalette.value;
  if (props.proxyActive || props.coreStarting) {
    curA.splice(0, 3, ...pal.colorA);
    curB.splice(0, 3, ...pal.colorB);
    curC.splice(0, 3, ...pal.colorC);
    curIntensity = 0.85;
  } else {
    curA.splice(0, 3, ...IDLE_COLOR_A);
    curB.splice(0, 3, ...IDLE_COLOR_B);
    curC.splice(0, 3, ...IDLE_COLOR_C);
    curIntensity = 0.24;
  }

  initWebGL(true);

  themeObserver = new MutationObserver(() => {
    isLightTheme = readIsLightTheme();
    if (shouldReduceMotion.value && isComponentActive && isWindowVisible.value) {
      drawStaticFrame();
    }
  });
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme", "class"],
  });

  window.addEventListener("mousemove", handlePointerMove, { passive: true });
  window.addEventListener("mouseleave", handlePointerLeave);
  window.addEventListener("focus", ensureWebGLHealthy);
  startLoop();
});

onActivated(() => {
  isComponentActive = true;
  isLightTheme = readIsLightTheme();
  ensureWebGLHealthy();
  startLoop();
});

onDeactivated(() => {
  isComponentActive = false;
  stopLoop();
  clearRecoveryTimer();
});

onBeforeUnmount(() => {
  isComponentActive = false;
  stopLoop();
  clearRecoveryTimer();
  themeObserver?.disconnect();
  themeObserver = null;
  window.removeEventListener("mousemove", handlePointerMove);
  window.removeEventListener("mouseleave", handlePointerLeave);
  window.removeEventListener("focus", ensureWebGLHealthy);
  disposeWebGL(true);
});
</script>

<template>
  <div class="energy-wing" :class="{ 'full-center': !proxyActive }">
    <div
      ref="coreStageRef"
      class="energy-core"
      :class="{ connected: proxyActive, starting: coreStarting }"
      :style="{
        '--core-accent': activePalette.accentCss,
        '--core-glow': activePalette.glowCss,
      }"
      role="button"
      tabindex="0"
      @click="emit('toggle')"
      @keydown.enter.prevent="emit('toggle')"
      @keydown.space.prevent="emit('toggle')"
      :title="proxyActive ? '网络已接管，点击安全释放并休眠' : '核心已待命，点击唤醒并接管流量'"
    >
      <div ref="stage3dRef" class="energy-stage-3d">
        <!-- WebGL 多维声波光弦画布宿主（上下文丢失时立即隐藏并重建，避免 WKWebView 白色哭脸占位） -->
        <div ref="canvasHostRef" v-show="webglReady" class="energy-canvas" aria-hidden="true"></div>

        <!-- WebGL 不可用或重建期间的纯 CSS 降级光环 -->
        <div v-if="!webglReady" class="energy-fallback-ring" aria-hidden="true"></div>

        <!-- 悬浮通透中心数据显示区 -->
        <div class="energy-hud">
          <!-- 启动中状态 -->
          <template v-if="coreStarting">
            <svg
              xmlns="http://www.w3.org/2000/svg"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="1.8"
              stroke-linecap="round"
              stroke-linejoin="round"
              class="hud-icon starting"
            >
              <path d="M21 12a9 9 0 1 1-6.219-8.56"></path>
            </svg>
            <span class="hud-state-text active">启动中...</span>
          </template>

          <!-- 已连接状态：悬浮通透 + 等大上下行速率 -->
          <template v-else-if="proxyActive">
            <div class="hud-mode-row">
              <span class="hud-dot"></span>
              <span class="hud-mode-label">{{ activePalette.label }}</span>
            </div>

            <div class="hud-speed-stack">
              <div class="hud-speed-line">
                <span class="hud-arrow down" aria-hidden="true">↓</span>
                <span class="hud-speed-val">{{ downParts.value }}</span>
                <span class="hud-speed-unit">{{ downParts.unit }}</span>
              </div>
              <div class="hud-speed-divider" aria-hidden="true"></div>
              <div class="hud-speed-line">
                <span class="hud-arrow up" aria-hidden="true">↑</span>
                <span class="hud-speed-val">{{ upParts.value }}</span>
                <span class="hud-speed-unit">{{ upParts.unit }}</span>
              </div>
            </div>
          </template>

          <!-- 待机状态 -->
          <template v-else>
            <svg
              xmlns="http://www.w3.org/2000/svg"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
              class="hud-icon idle"
            >
              <path d="M18.36 6.64a9 9 0 1 1-12.73 0"></path>
              <line x1="12" y1="2" x2="12" y2="12"></line>
            </svg>
            <span class="hud-state-text idle">TAP TO CONNECT</span>
          </template>
        </div>
      </div>
    </div>

    <!-- 关闭代理时的极简状态说明 -->
    <IdleTipsPanel v-if="!proxyActive" />
  </div>
</template>

<style scoped>
.energy-wing {
  display: flex;
  justify-content: center;
  align-items: center;
  height: 340px;
}

.energy-wing.full-center {
  flex-direction: column;
  height: auto;
  gap: 28px;
  justify-content: center;
  align-items: center;
}

.energy-core {
  position: relative;
  width: 340px;
  height: 340px;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  user-select: none;
  perspective: 760px;
  transition: transform var(--duration-fast) var(--ease-out);
}

.energy-core:hover {
  transform: scale(1.03);
}

.energy-core:active {
  transform: scale(0.985);
}

.energy-stage-3d {
  position: relative;
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  will-change: transform;
}

.energy-canvas {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  display: block;
  pointer-events: none;
}

.energy-fallback-ring {
  position: absolute;
  inset: 46px;
  border-radius: 50%;
  border: 2px solid var(--core-accent);
  box-shadow: 0 0 28px var(--core-glow), inset 0 0 20px var(--core-glow);
  opacity: 0.8;
  pointer-events: none;
}

.energy-core:not(.connected):not(.starting) .energy-fallback-ring {
  border-color: var(--border-normal);
  box-shadow: none;
  opacity: 0.45;
}

/* 悬浮通透中心数据显示区（无硬边框，柔和中心遮罩确保数字清晰） */
.energy-hud {
  position: relative;
  z-index: 2;
  width: 178px;
  height: 178px;
  border-radius: 50%;
  background: radial-gradient(
    circle,
    color-mix(in srgb, var(--layer-0) 76%, transparent) 0%,
    color-mix(in srgb, var(--layer-0) 32%, transparent) 64%,
    transparent 100%
  );
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
  pointer-events: none;
  padding: 14px;
}

.hud-mode-row {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
}

.hud-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--core-accent);
  box-shadow: 0 0 8px var(--core-accent);
}

.hud-mode-label {
  font-size: 10.5px;
  font-weight: var(--weight-semibold);
  letter-spacing: 2px;
  color: var(--text-secondary);
}

/* 等大上下行速率栈 */
.hud-speed-stack {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  width: 100%;
}

.hud-speed-line {
  display: inline-flex;
  align-items: baseline;
  justify-content: center;
  gap: 5px;
  line-height: 1.05;
}

.hud-arrow {
  font-size: 14px;
  font-weight: var(--weight-semibold);
  opacity: 0.9;
}

.hud-arrow.down {
  color: var(--core-accent);
}

.hud-arrow.up {
  color: var(--text-secondary);
}

.hud-speed-val {
  font-size: 23px;
  font-weight: var(--weight-semibold);
  letter-spacing: -0.5px;
  font-variant-numeric: tabular-nums;
  color: var(--text-primary);
}

.hud-speed-unit {
  font-size: 11.5px;
  font-weight: var(--weight-medium);
  color: var(--text-secondary);
  min-width: 30px;
  text-align: left;
}

.hud-speed-divider {
  width: 66px;
  height: 1px;
  background: linear-gradient(90deg, transparent, var(--border-normal), transparent);
  opacity: 0.7;
}

.hud-icon {
  width: 46px;
  height: 46px;
  margin-bottom: 8px;
  transition: color 0.3s ease;
}

.hud-icon.starting {
  color: var(--core-accent);
  filter: drop-shadow(0 0 8px var(--core-glow));
  animation: core-spin 1.15s linear infinite;
}

.hud-icon.idle {
  color: var(--text-secondary);
}

.hud-state-text {
  font-size: 11px;
  font-weight: var(--weight-bold);
  letter-spacing: 1.8px;
  transition: color 0.3s ease;
}

.hud-state-text.active {
  color: var(--core-accent);
  text-shadow: 0 0 8px var(--core-glow);
}

.hud-state-text.idle {
  color: var(--text-secondary);
  letter-spacing: 1.4px;
}

.energy-core:hover .hud-icon.idle,
.energy-core:hover .hud-state-text.idle {
  color: var(--text-primary);
}

@keyframes core-spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
