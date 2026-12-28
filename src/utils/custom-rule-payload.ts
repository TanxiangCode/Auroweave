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
  { id: "productivity", label: "效率与办公" },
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
      "businessaicode.googleapis.com",
      "robinfrontend-pa.googleapis.com",
      "robin-pa.googleapis.com",
      "signaler-pa.googleapis.com",
      "signaler-pa.clients6.google.com",
      "play.googleapis.com",
      "proactivebackend-pa.googleapis.com",
      "geller-pa.googleapis.com",
      "antigravity.google",
      "antigravity.google.com",
      "www.googleapis.com",
      "oauth2.googleapis.com",
      "accounts.google.com",
    ],
    description: "Google Gemini 网页端、AI Studio、NotebookLM、API、Antigravity 与登录认证域名组",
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
  {
    id: "xai",
    category: "ai",
    label: "xAI / Grok",
    name: "xAI 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "x.ai",
      "grok.com",
    ],
    description: "Grok 对话、xAI API 与官网域名组",
  },
  {
    id: "microsoft-copilot",
    category: "ai",
    label: "Microsoft Copilot",
    name: "Microsoft Copilot 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "copilot.microsoft.com",
      "copilot.com",
    ],
    description: "Microsoft Copilot 网页端与客户端域名组",
  },
  {
    id: "ai-others",
    category: "ai",
    label: "其他 AI 平台",
    name: "其他 AI 平台域名组",
    rule_type: "domain_suffix",
    payloads: [
      "meta.ai",
      "mistral.ai",
      "poe.com",
      "openrouter.ai",
      "midjourney.com",
    ],
    description: "Meta AI、Mistral、Poe、OpenRouter 与 Midjourney 域名组",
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
      "dockerstatic.com",
      "gcr.io",
      "pkg.dev",
      "quay.io",
      "mcr.microsoft.com",
      "nvcr.io",
      "cgr.dev",
      "public.ecr.aws",
      "k8s.io",
    ],
    description: "Docker Hub、GCR、MCR、Quay、Chainguard 与 ECR 公共镜像域名组（GHCR 见 GitHub 组）",
  },
  {
    id: "pkg-registries",
    category: "dev",
    label: "开发包仓库",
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
      "nodejs.org",
      "pypi.org",
      "pythonhosted.org",
      "crates.io",
      "rust-lang.org",
      "rustup.rs",
      "golang.org",
      "go.dev",
      "repo1.maven.org",
      "gradle.org",
      "nuget.org",
      "rubygems.org",
      "packagist.org",
      "unpkg.com",
      "cdn.jsdelivr.net",
      "esm.sh",
    ],
    description: "Node.js / Deno / Bun、Python、Rust、Go、Maven、NuGet、Ruby、Composer 与前端 CDN 域名组",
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
    label: "Cloudflare / Vercel / Netlify",
    name: "Cloudflare & Vercel 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "cloudflare.com",
      "workers.dev",
      "pages.dev",
      "r2.dev",
      "cloudflarestorage.com",
      "trycloudflare.com",
      "vercel.com",
      "vercel.app",
      "netlify.com",
      "netlify.app",
    ],
    description: "Cloudflare Workers / Pages / R2 存储、Vercel 与 Netlify 云部署平台域名组",
  },
  {
    id: "gitlab-bitbucket",
    category: "dev",
    label: "GitLab / Bitbucket",
    name: "GitLab & Bitbucket 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "gitlab.com",
      "gitlab.io",
      "bitbucket.org",
    ],
    description: "GitLab / GitLab Pages 与 Bitbucket 代码托管域名组",
  },
  {
    id: "stackoverflow",
    category: "dev",
    label: "Stack Overflow",
    name: "Stack Overflow 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "stackoverflow.com",
      "stackexchange.com",
      "sstatic.net",
    ],
    description: "Stack Overflow、Stack Exchange 社区与静态资源域名组",
  },
  {
    id: "jetbrains",
    category: "dev",
    label: "JetBrains",
    name: "JetBrains 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "jetbrains.com",
      "jetbrains.net",
    ],
    description: "IntelliJ IDEA、PyCharm 等 IDE 下载、插件市场、账号与 Toolbox 域名组",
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
      "youtube.googleapis.com",
      "youtubeanalytics.googleapis.com",
      "youtube-nocookie.com",
      "youtubekids.com",
    ],
    description: "YouTube 视频流、频道头像、封面图、播放器接口与 Data API 域名组",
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
  {
    id: "twitch",
    category: "media",
    label: "Twitch",
    name: "Twitch 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "twitch.tv",
      "ttvnw.net",
      "jtvnw.net",
      "twitchcdn.net",
    ],
    description: "Twitch 直播站点与视频分发 CDN 域名组",
  },
  {
    id: "tiktok",
    category: "media",
    label: "TikTok",
    name: "TikTok 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "tiktok.com",
      "tiktokv.com",
      "tiktokcdn.com",
      "tiktokcdn-us.com",
    ],
    description: "TikTok 主站、接口与视频 CDN 域名组",
  },
  {
    id: "prime-video",
    category: "media",
    label: "Prime Video",
    name: "Prime Video 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "primevideo.com",
      "amazonvideo.com",
      "aiv-cdn.net",
    ],
    description: "Amazon Prime Video 播放页与视频分发 CDN 域名组",
  },
  {
    id: "max",
    category: "media",
    label: "HBO Max / Max",
    name: "Max 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "max.com",
      "hbomax.com",
    ],
    description: "HBO Max（现 Max）播放页面与接口域名组",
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
    id: "telegram-ip",
    category: "social",
    label: "Telegram IP 段",
    name: "Telegram IP 段",
    rule_type: "ip_cidr",
    // 来源：https://core.telegram.org/resources/cidr.txt（官方直连网段，MTProto 常按 IP 直连，域名规则匹配不到）
    payloads: [
      "91.105.192.0/23",
      "91.108.4.0/22",
      "91.108.8.0/22",
      "91.108.12.0/22",
      "91.108.16.0/22",
      "91.108.20.0/22",
      "91.108.56.0/22",
      "149.154.160.0/20",
      "185.76.151.0/24",
      "2001:67c:4e8::/48",
      "2001:b28:f23c::/48",
      "2001:b28:f23d::/48",
      "2001:b28:f23f::/48",
      "2a0a:f280::/32",
    ],
    description: "Telegram 官方 IP 网段（含 IPv4/IPv6），覆盖按 IP 直连的 MTProto 流量",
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
  {
    id: "reddit",
    category: "social",
    label: "Reddit",
    name: "Reddit 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "reddit.com",
      "redd.it",
      "redditmedia.com",
      "redditstatic.com",
    ],
    description: "Reddit 主站、媒体托管、短链与静态资源域名组",
  },
  {
    id: "meta",
    category: "social",
    label: "Meta（Facebook / Instagram / WhatsApp）",
    name: "Meta 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "facebook.com",
      "fb.com",
      "fbcdn.net",
      "instagram.com",
      "cdninstagram.com",
      "whatsapp.com",
      "whatsapp.net",
      "threads.com",
      "threads.net",
      "meta.com",
    ],
    description: "Facebook、Instagram、WhatsApp 与 Threads 域名组",
  },
  {
    id: "linkedin",
    category: "social",
    label: "LinkedIn",
    name: "LinkedIn 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "linkedin.com",
      "licdn.com",
      "lnkd.in",
    ],
    description: "LinkedIn 主站、媒体 CDN 与短链域名组",
  },
  {
    id: "bluesky-mastodon",
    category: "social",
    label: "Bluesky / Mastodon",
    name: "Bluesky & Mastodon 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "bsky.app",
      "bsky.social",
      "mastodon.social",
    ],
    description: "Bluesky 与 Mastodon 去中心化社交域名组",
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
  {
    id: "playstation",
    category: "gaming",
    label: "PlayStation",
    name: "PlayStation 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "playstation.com",
      "playstation.net",
      "sonyentertainmentnetwork.com",
    ],
    description: "PlayStation 商店、PSN 账号与联机服务域名组",
  },
  {
    id: "xbox",
    category: "gaming",
    label: "Xbox",
    name: "Xbox 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "xbox.com",
      "xboxlive.com",
    ],
    description: "Xbox 商店、Xbox Live 账号与云服务域名组",
  },
  {
    id: "nintendo",
    category: "gaming",
    label: "Nintendo",
    name: "Nintendo 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "nintendo.com",
      "nintendo.net",
      "nintendo-europe.com",
    ],
    description: "Nintendo eShop、账号与联机服务域名组",
  },
  {
    id: "riot",
    category: "gaming",
    label: "Riot Games",
    name: "Riot Games 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "riotgames.com",
      "leagueoflegends.com",
      "valorant.com",
      "riotclient.com",
      "riotcdn.net",
    ],
    description: "英雄联盟、Valorant 与 Riot Client 域名组",
  },
  {
    id: "blizzard",
    category: "gaming",
    label: "Blizzard / Battle.net",
    name: "暴雪战网域名组",
    rule_type: "domain_suffix",
    payloads: [
      "blizzard.com",
      "battle.net",
    ],
    description: "暴雪官网与 Battle.net 战网客户端域名组",
  },
  {
    id: "pc-launchers",
    category: "gaming",
    label: "EA / Ubisoft / GOG / itch.io",
    name: "PC 游戏平台域名组",
    rule_type: "domain_suffix",
    payloads: [
      "ea.com",
      "origin.com",
      "ubisoft.com",
      "gog.com",
      "itch.io",
    ],
    description: "EA App、Origin、Ubisoft Connect、GOG 与 itch.io 域名组",
  },

  // ---- 效率与办公 ----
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
      "gmail.com",
      "googlemail.com",
      "google.dev",
      "g.co",
      "goo.gl",
      "gvt1.com",
      "gvt2.com",
      "google.com.hk",
      "google.com.tw",
      "google.co.jp",
      "google.co.kr",
      "google.com.sg",
      "google.co.uk",
      "google.de",
      "google.fr",
      "google.ca",
      "google.com.au",
      "google.co.in",
      "google.ru",
    ],
    description: "Google 搜索、Gmail、Drive、公共 API、更新分发 CDN 与各地区域名组",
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
      "office.net",
      "microsoft.com",
      "microsoftonline.com",
      "microsoft365.com",
      "live.com",
      "outlook.com",
      "hotmail.com",
      "aka.ms",
      "onenote.com",
    ],
    description: "OneDrive、SharePoint、Microsoft 365 与 Outlook / Hotmail 邮箱域名组",
  },
  {
    id: "notion",
    category: "productivity",
    label: "Notion",
    name: "Notion 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "notion.so",
      "notion.site",
      "notion.com",
    ],
    description: "Notion 工作区、公开页面与官网域名组",
  },
  {
    id: "slack",
    category: "productivity",
    label: "Slack",
    name: "Slack 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "slack.com",
      "slack-edge.com",
      "slack-msgs.com",
    ],
    description: "Slack 工作区、消息推送与边缘资源域名组",
  },
  {
    id: "zoom",
    category: "productivity",
    label: "Zoom",
    name: "Zoom 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "zoom.us",
      "zoom.com",
      "zoomcdn.com",
    ],
    description: "Zoom 会议、官网与静态资源 CDN 域名组",
  },
  {
    id: "atlassian",
    category: "productivity",
    label: "Atlassian / Trello",
    name: "Atlassian 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "atlassian.net",
      "atlassian.com",
      "jira.com",
      "trello.com",
    ],
    description: "Jira、Confluence、Atlassian 账号与 Trello 域名组",
  },
  {
    id: "dropbox",
    category: "productivity",
    label: "Dropbox",
    name: "Dropbox 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "dropbox.com",
      "dropboxusercontent.com",
      "dropboxapi.com",
      "dropboxstatic.com",
    ],
    description: "Dropbox 网盘、预览资源、API 与静态资源域名组",
  },
  {
    id: "apple",
    category: "productivity",
    label: "Apple / iCloud",
    name: "Apple 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "apple.com",
      "icloud.com",
      "mzstatic.com",
      "cdn-apple.com",
      "apple-cloudkit.com",
    ],
    description: "Apple 官网、iCloud 云服务、App Store 资源与推送域名组",
  },
  {
    id: "adobe",
    category: "productivity",
    label: "Adobe",
    name: "Adobe 域名组",
    rule_type: "domain_suffix",
    payloads: [
      "adobe.com",
      "adobe.io",
      "typekit.net",
    ],
    description: "Adobe 官网、Creative Cloud API 与字体服务域名组",
  },
  {
    id: "design-tools",
    category: "productivity",
    label: "Figma / Canva / Miro",
    name: "设计协作域名组",
    rule_type: "domain_suffix",
    payloads: [
      "figma.com",
      "canva.com",
      "miro.com",
    ],
    description: "Figma、Canva 与 Miro 在线设计协作域名组",
  },
];

/**
 * 校验单条域名后缀/完整域名条目格式：
 * 必须全小写、无协议头/路径/通配符/首尾点，且每段仅含字母数字与连字符
 */
export function isValidDomainEntry(entry: string): boolean {
  if (!entry || entry !== entry.trim() || entry !== entry.toLowerCase()) return false;
  if (entry.startsWith(".") || entry.startsWith("*.") || entry.includes("/") || entry.includes(":")) {
    return false;
  }
  return /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$/.test(entry);
}

/**
 * 校验单条 IP CIDR 条目格式：IPv4 或 IPv6 地址 + 合法的前缀长度
 */
export function isValidCidrEntry(entry: string): boolean {
  if (!entry || entry !== entry.trim()) return false;
  const parts = entry.split("/");
  if (parts.length !== 2) return false;
  const [addr, prefixStr] = parts;
  if (!/^(0|[1-9]\d*)$/.test(prefixStr)) return false;
  const prefix = Number(prefixStr);

  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(addr)) {
    const octets = addr.split(".").map(Number);
    if (octets.some((n) => n < 0 || n > 255)) return false;
    return prefix >= 0 && prefix <= 32;
  }

  if (!addr.includes(":") || !/^[0-9a-fA-F:]+$/.test(addr)) return false;
  // IPv6 仅允许最多一次 "::" 压缩
  if (addr.indexOf("::") !== addr.lastIndexOf("::")) return false;
  const groups = addr.split(":");
  const present = groups.filter((g) => g.length > 0);
  if (present.some((g) => g.length > 4)) return false;
  const hasCompression = addr.includes("::");
  if (!hasCompression && present.length !== 8) return false;
  // "::" 至少代表 1 组，压缩后总组数不得超过 8
  if (hasCompression && 8 - present.length < 1) return false;
  return prefix >= 0 && prefix <= 128;
}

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

/** 已有自定义规则的最小结构（预设库判定“已添加”与重叠提示用） */
export interface ExistingCustomRuleLike {
  name?: string;
  rule_type: string;
  payload: string;
  enabled?: boolean;
}

/** 预设与某条已有规则的重叠详情 */
export interface PresetOverlapInfo {
  ruleName: string;
  ruleType: string;
  count: number;
  sample: string[];
}

function ruleItemCoversPresetItem(ruleType: string, ruleItem: string, presetItem: string): boolean {
  if (ruleType === "domain") return presetItem === ruleItem;
  if (ruleType === "domain_suffix") {
    return presetItem === ruleItem || presetItem.endsWith(`.${ruleItem}`);
  }
  if (ruleType === "domain_keyword") return presetItem.includes(ruleItem);
  if (ruleType === "ip_cidr") return presetItem === ruleItem;
  return false;
}

/**
 * 找出预设条目已被哪些现有规则命中（域名类预设对应域名/后缀/关键字规则，IP 类预设对应 ip_cidr 规则）
 * 后端按列表顺序逐条匹配，已有规则均排在新添加的预设组之前，因此重叠项会先被已有规则命中
 */
export function computePresetOverlaps(
  preset: Pick<CustomRulePreset, "rule_type" | "payloads">,
  rules: ExistingCustomRuleLike[]
): PresetOverlapInfo[] {
  if (preset.rule_type === "ip_cidr") {
    const result: PresetOverlapInfo[] = [];
    for (const rule of rules) {
      if (rule.enabled === false || rule.rule_type !== "ip_cidr") continue;
      const items = new Set(parseCustomRulePayloads(rule.rule_type, rule.payload));
      const hit = preset.payloads.filter((presetItem) => items.has(presetItem));
      if (hit.length === 0) continue;
      result.push({
        ruleName: (rule.name || "").trim() || getCustomRuleDisplayTitle(rule),
        ruleType: rule.rule_type,
        count: hit.length,
        sample: hit.slice(0, 3),
      });
    }
    return result;
  }
  if (preset.rule_type !== "domain_suffix" && preset.rule_type !== "domain") return [];
  const result: PresetOverlapInfo[] = [];
  for (const rule of rules) {
    if (rule.enabled === false) continue;
    if (rule.rule_type !== "domain" && rule.rule_type !== "domain_suffix" && rule.rule_type !== "domain_keyword") {
      continue;
    }
    const items = parseCustomRulePayloads(rule.rule_type, rule.payload);
    if (items.length === 0) continue;
    const hit = preset.payloads.filter((presetItem) =>
      items.some((ruleItem) => ruleItemCoversPresetItem(rule.rule_type, ruleItem, presetItem))
    );
    if (hit.length === 0) continue;
    const ruleName = (rule.name || "").trim() || getCustomRuleDisplayTitle(rule);
    result.push({
      ruleName,
      ruleType: rule.rule_type,
      count: hit.length,
      sample: hit.slice(0, 3),
    });
  }
  return result;
}

/**
 * 判断预设是否已完整存在于自定义规则中（同类型且已有规则包含预设的全部条目）
 */
export function isPresetAdded(
  preset: Pick<CustomRulePreset, "rule_type" | "payloads"> & { id?: string },
  rules: ExistingCustomRuleLike[]
): boolean {
  return rules.some((rule) => {
    if (rule.rule_type === "rule_set" && preset.id) {
      const ids = new Set(
        parseCustomRulePayloads("rule_set", rule.payload).map((s) =>
          s.toLowerCase().replace(/\.srs$/, "")
        )
      );
      if (ids.has(preset.id.toLowerCase())) return true;
    }
    if (rule.rule_type !== preset.rule_type) return false;
    const items = new Set(parseCustomRulePayloads(rule.rule_type, rule.payload));
    return preset.payloads.every((p) => items.has(p));
  });
}

/**
 * 在已有自定义规则中查找与预设对应的规则（用于「载入编辑」时沿用原规则出站并合并条目，避免覆盖出站或产生重复规则）：
 * 1. 优先匹配同类型且已包含预设全部条目的规则（同名优先）；
 * 2. 其次匹配同类型且名称相同的规则（兼容预设新增域名后对旧版规则做增量更新）。
 */
export function findExistingRuleForPreset<T extends ExistingCustomRuleLike>(
  preset: Pick<CustomRulePreset, "name" | "rule_type" | "payloads">,
  rules: T[]
): T | undefined {
  const fullMatches = rules.filter((rule) => {
    if (rule.rule_type !== preset.rule_type) return false;
    const items = new Set(parseCustomRulePayloads(rule.rule_type, rule.payload));
    return preset.payloads.every((p) => items.has(p));
  });
  if (fullMatches.length > 0) {
    return (
      fullMatches.find((r) => (r.name || "").trim() === preset.name) ??
      fullMatches[0]
    );
  }
  return rules.find(
    (rule) =>
      rule.rule_type === preset.rule_type &&
      (rule.name || "").trim() === preset.name
  );
}

/**
 * 将预设条目保序去重合并到已有规则 payload 中：保留用户原有自定义条目，追加预设新增条目
 */
export function mergePresetPayloads(
  ruleType: string,
  existingPayload: string,
  presetPayloads: string[]
): string {
  const merged = parseCustomRulePayloads(ruleType, existingPayload);
  const seen = new Set(merged);
  for (const item of presetPayloads) {
    if (!seen.has(item)) {
      seen.add(item);
      merged.push(item);
    }
  }
  return merged.join("\n");
}
