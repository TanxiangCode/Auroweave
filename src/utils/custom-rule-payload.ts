/**
 * 自定义分流规则多条目解析、格式化与常用域名组预设
 *
 * 与 Rust 后端 `parse_custom_rule_payloads` 保持完全一致的拆分规则：
 * - `domain_regex` 仅按换行拆分（保留正则中的 `{1,3}` 逗号）
 * - 其他类型支持换行、中英文逗号、分号、顿号、空格拆分及 `#` 行内注释
 */

export type CustomRulePresetCategory =
  | "ai"
  | "dev"
  | "media"
  | "social"
  | "gaming"
  | "productivity";

export const CUSTOM_RULE_PRESET_CATEGORIES: Array<{
  id: "all" | CustomRulePresetCategory;
  label: string;
}> = [
  { id: "all", label: "全部" },
  { id: "ai", label: "AI 大模型" },
  { id: "dev", label: "开发与云" },
  { id: "media", label: "流媒体" },
  { id: "social", label: "社交通讯" },
  { id: "gaming", label: "游戏平台" },
  { id: "productivity", label: "谷歌与办公" },
];

export interface CustomRulePreset {
  id: string;
  category: CustomRulePresetCategory;
  label: string;
  name: string;
  rule_type: "domain" | "domain_suffix" | "domain_keyword" | "domain_regex" | "ip_cidr";
  payloads: string[];
  description: string;
}

/** 常用生态域名组预设（按 6 大场景分类，供独立预设库弹窗选用） */
export const CUSTOM_RULE_PRESETS: CustomRulePreset[] = [
  // ---- AI 大模型 ----
  {
    id: "gemini",
    category: "ai",
    label: "Gemini / Google AI",
    name: "Gemini 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "gemini.google.com",
      "generativelanguage.googleapis.com",
      "aistudio.google.com",
      "makersuite.google.com",
      "alkalimakersuite-pa.clients6.google.com",
      "ai.google.dev",
      "deepmind.com",
      "deepmind.google",
      "bard.google.com",
      "notebooklm.google.com",
      "notebooklm.google",
      "labs.google",
      "labs.google.com",
      "jules.google.com",
      "daily-cloudcode-pa.googleapis.com",
      "cloudcode-pa.googleapis.com",
      "jetski-webchannel.googleapis.com",
      "aicode.googleapis.com",
      "play.googleapis.com",
      "proactivebackend-pa.googleapis.com",
      "geller-pa.googleapis.com",
    ],
    description: "Google Gemini 网页端、AI Studio、NotebookLM、API 与 Antigravity 接口域名组",
  },
  {
    id: "openai",
    category: "ai",
    label: "OpenAI / ChatGPT",
    name: "OpenAI 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "openai.com",
      "chatgpt.com",
      "chat.com",
      "oaistatic.com",
      "oaiusercontent.com",
      "sora.com",
      "openaiapi-site.azureedge.net",
    ],
    description: "ChatGPT、Sora 与 OpenAI API 核心域名组",
  },
  {
    id: "claude",
    category: "ai",
    label: "Claude / Anthropic",
    name: "Claude 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "claude.ai",
      "claude.com",
      "clau.de",
      "anthropic.com",
      "claudeusercontent.com",
    ],
    description: "Anthropic Claude 网页端与 API 接口域名组",
  },
  {
    id: "perplexity",
    category: "ai",
    label: "Perplexity AI",
    name: "Perplexity 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "perplexity.ai",
      "perplexity.com",
      "pplx.ai",
    ],
    description: "Perplexity AI 搜索与客户端接口域名组",
  },
  {
    id: "cursor-windsurf",
    category: "ai",
    label: "Cursor / Windsurf AI",
    name: "AI IDE 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "cursor.sh",
      "cursor.com",
      "cursorapi.com",
      "cursor-cdn.com",
      "codeium.com",
      "codeiumdata.com",
      "windsurf.com",
    ],
    description: "Cursor 与 Windsurf / Codeium 编辑器 AI 补全与对话域名组",
  },

  // ---- 开发与云 ----
  {
    id: "github",
    category: "dev",
    label: "GitHub 生态",
    name: "GitHub 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "github.com",
      "githubusercontent.com",
      "githubassets.com",
      "github.io",
      "github.dev",
      "ghcr.io",
      "githubstatus.com",
      "githubapp.com",
      "githubcopilot.com",
      "github.blog",
      "githubnext.com",
    ],
    description: "GitHub 仓库、Release 下载、Raw 资源、Copilot 与容器镜像域名组",
  },
  {
    id: "docker",
    category: "dev",
    label: "Docker / 容器镜像",
    name: "Docker 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "docker.com",
      "docker.io",
      "dockerhub.com",
      "ghcr.io",
      "gcr.io",
      "pkg.dev",
      "quay.io",
      "mcr.microsoft.com",
      "nvcr.io",
      "k8s.io",
    ],
    description: "Docker Hub、GHCR、GCR、MCR、Quay 与 Kubernetes 镜像拉取域名组",
  },
  {
    id: "pkg-registries",
    category: "dev",
    label: "NPM / PyPI / Crates 包源",
    name: "开发包仓库域名组",
    rule_type: "domain_suffix",
    payloads: [
      "npmjs.org",
      "npmjs.com",
      "yarnpkg.com",
      "pnpm.io",
      "jsr.io",
      "deno.land",
      "bun.sh",
      "pypi.org",
      "pythonhosted.org",
      "crates.io",
      "rust-lang.org",
      "rustup.rs",
      "golang.org",
      "go.dev",
    ],
    description: "Node.js、Deno、Bun、Python、Rust 与 Go 官方包管理与依赖拉取域名组",
  },
  {
    id: "huggingface",
    category: "dev",
    label: "HuggingFace",
    name: "HuggingFace 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "huggingface.co",
      "huggingface.tech",
      "hf.co",
      "hf.space",
    ],
    description: "HuggingFace 模型权重下载、Spaces 与数据集域名组",
  },
  {
    id: "cloudflare-vercel",
    category: "dev",
    label: "Cloudflare / Vercel",
    name: "Cloudflare & Vercel 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "cloudflare.com",
      "workers.dev",
      "pages.dev",
      "r2.dev",
      "vercel.com",
      "vercel.app",
      "netlify.com",
      "netlify.app",
    ],
    description: "Cloudflare Workers/Pages/R2、Vercel 与 Netlify 云部署平台域名组",
  },

  // ---- 流媒体 ----
  {
    id: "youtube",
    category: "media",
    label: "YouTube",
    name: "YouTube 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "youtube.com",
      "youtu.be",
      "yt.be",
      "googlevideo.com",
      "ytimg.com",
      "ggpht.com",
      "youtubei.googleapis.com",
      "youtube-nocookie.com",
      "youtubekids.com",
    ],
    description: "YouTube 视频流、频道头像、封面图与播放器接口域名组",
  },
  {
    id: "netflix",
    category: "media",
    label: "Netflix",
    name: "Netflix 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "netflix.com",
      "netflix.net",
      "nflxvideo.net",
      "nflximg.net",
      "nflximg.com",
      "nflxso.net",
      "nflxext.com",
      "fast.com",
    ],
    description: "Netflix 流媒体播放、CDN 视频分片与 Fast 测速域名组",
  },
  {
    id: "disney",
    category: "media",
    label: "Disney+",
    name: "Disney+ 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "disneyplus.com",
      "disney-plus.net",
      "disneystreaming.com",
      "disney.io",
      "registerdisney.go.com",
      "bamgrid.com",
      "dssott.com",
    ],
    description: "Disney+ 流媒体播放、账号认证与媒体分发域名组",
  },
  {
    id: "spotify",
    category: "media",
    label: "Spotify",
    name: "Spotify 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "spotify.com",
      "spoti.fi",
      "scdn.co",
      "spotifycdn.com",
      "spotifycdn.net",
      "pscdn.co",
    ],
    description: "Spotify 音频流、短链、专辑封面与客户端登录域名组",
  },

  // ---- 社交通讯 ----
  {
    id: "telegram",
    category: "social",
    label: "Telegram",
    name: "Telegram 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "telegram.org",
      "telegram.me",
      "t.me",
      "tg.dev",
      "telegra.ph",
      "tdesktop.com",
      "telesco.pe",
      "cdn-telegram.org",
      "fragment.com",
    ],
    description: "Telegram 客户端、短链、CDN 与 Telegraph 图文域名组",
  },
  {
    id: "discord",
    category: "social",
    label: "Discord",
    name: "Discord 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "discord.com",
      "discord.co",
      "discord.gg",
      "discord.new",
      "discordapp.com",
      "discordapp.net",
      "discord.media",
      "discordcdn.com",
      "discordstatus.com",
    ],
    description: "Discord 语音/文字频道、附件媒体与邀请链接域名组",
  },
  {
    id: "twitter-x",
    category: "social",
    label: "X / Twitter",
    name: "X (Twitter) 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "x.com",
      "twitter.com",
      "twimg.com",
      "twttr.com",
      "tweetdeck.com",
      "t.co",
    ],
    description: "X / Twitter 主站、媒体图片与短链域名组",
  },

  // ---- 游戏平台 ----
  {
    id: "steam",
    category: "gaming",
    label: "Steam",
    name: "Steam 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "steampowered.com",
      "steamcommunity.com",
      "steamstatic.com",
      "steamcontent.com",
      "steamgames.com",
      "steamserver.net",
      "steamusercontent.com",
      "s.team",
    ],
    description: "Steam 商店、社区与游戏下载 CDN 域名组",
  },
  {
    id: "epic",
    category: "gaming",
    label: "Epic Games",
    name: "Epic Games 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "epicgames.com",
      "epicgames.dev",
      "unrealengine.com",
      "fortnite.com",
    ],
    description: "Epic Games 商城与虚幻引擎资源域名组",
  },

  // ---- 谷歌与办公 ----
  {
    id: "google",
    category: "productivity",
    label: "Google 核心服务",
    name: "Google 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "google.com",
      "googleapis.com",
      "gstatic.com",
      "googleusercontent.com",
      "ggpht.com",
      "gmail.com",
      "google.dev",
      "g.co",
      "goo.gl",
      "gvt1.com",
      "gvt2.com",
    ],
    description: "Google 搜索、Gmail、Drive、公共 API 与更新分发 CDN 域名组",
  },
  {
    id: "microsoft",
    category: "productivity",
    label: "Microsoft / OneDrive",
    name: "Microsoft 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "onedrive.com",
      "1drv.ms",
      "sharepoint.com",
      "office.com",
      "office365.com",
      "microsoft.com",
      "microsoftonline.com",
      "live.com",
    ],
    description: "OneDrive、SharePoint 与 Microsoft 365 国际云办公域名组",
  },
];

/**
 * 解析规则 payload 中的多个匹配项（保序去重）
 */
export function parseCustomRulePayloads(ruleType: string, payload: string): string[] {
  const result: string[] = [];
  const seen = new Set<string>();

  for (const rawLine of (payload || "").split(/\r?\n/)) {
    const trimmedLine = rawLine.trim();
    if (!trimmedLine) continue;

    if (ruleType === "domain_regex") {
      if (!seen.has(trimmedLine)) {
        seen.add(trimmedLine);
        result.push(trimmedLine);
      }
      continue;
    }

    // 非正则类型支持 # 行内注释
    const hashIdx = trimmedLine.indexOf("#");
    const cleanLine = (hashIdx >= 0 ? trimmedLine.slice(0, hashIdx) : trimmedLine).trim();
    if (!cleanLine) continue;

    for (const token of cleanLine.split(/[,，、;；\s]+/)) {
      const item = token.trim();
      if (item && !seen.has(item)) {
        seen.add(item);
        result.push(item);
      }
    }
  }

  return result;
}

/**
 * 清洗并规范化为换行拼接的存储字符串
 */
export function normalizeCustomRulePayload(ruleType: string, payload: string): string {
  return parseCustomRulePayloads(ruleType, payload).join("\n");
}

/**
 * 计算规则卡片/提示中的展示标题（优先展示组名，其次回退主域名 + 数量）
 */
export function getCustomRuleDisplayTitle(rule: {
  name?: string;
  payload: string;
  rule_type: string;
}): string {
  const customName = (rule.name || "").trim();
  if (customName) return customName;

  const items = parseCustomRulePayloads(rule.rule_type, rule.payload);
  if (items.length === 0) return rule.payload.trim();
  if (items.length === 1) return items[0];
  return `${items[0]} 等 ${items.length} 项`;
}
