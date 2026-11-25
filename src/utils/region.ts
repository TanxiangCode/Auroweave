/**
 * 地区代码 → 中文显示名 工具
 * 作者: TanXiang
 *
 * 与后端 detect_region 产出的 ISO 3166-1 alpha-2 代码对齐（config_builder.rs
 * 的 FLAG_REGION / CN_KEYWORD_REGION / EN_TOKEN_REGION 均输出该类代码）。
 * 中国香港/澳门/台湾按"中国香港/中国澳门/中国台湾"表述。
 */

/** 地区代码 → 中文名（覆盖代理出口高频区；未收录返回原码大写） */
const REGION_NAMES: Record<string, string> = {
  // 中国港澳台（属地表述）
  HK: "中国香港",
  MO: "中国澳门",
  TW: "中国台湾",
  CN: "中国大陆",
  // 亚洲
  JP: "日本",
  KR: "韩国",
  SG: "新加坡",
  MY: "马来西亚",
  TH: "泰国",
  VN: "越南",
  ID: "印度尼西亚",
  PH: "菲律宾",
  IN: "印度",
  KH: "柬埔寨",
  LA: "老挝",
  MM: "缅甸",
  BD: "孟加拉国",
  PK: "巴基斯坦",
  KZ: "哈萨克斯坦",
  UZ: "乌兹别克斯坦",
  AZ: "阿塞拜疆",
  GE: "格鲁吉亚",
  // 美洲
  US: "美国",
  CA: "加拿大",
  MX: "墨西哥",
  BR: "巴西",
  AR: "阿根廷",
  CL: "智利",
  CO: "哥伦比亚",
  PE: "秘鲁",
  // 欧洲
  GB: "英国",
  UK: "英国",
  IE: "爱尔兰",
  FR: "法国",
  DE: "德国",
  IT: "意大利",
  ES: "西班牙",
  PT: "葡萄牙",
  NL: "荷兰",
  BE: "比利时",
  CH: "瑞士",
  AT: "奥地利",
  SE: "瑞典",
  NO: "挪威",
  DK: "丹麦",
  FI: "芬兰",
  PL: "波兰",
  CZ: "捷克",
  HU: "匈牙利",
  RO: "罗马尼亚",
  BG: "保加利亚",
  GR: "希腊",
  UA: "乌克兰",
  RU: "俄罗斯",
  TR: "土耳其",
  RS: "塞尔维亚",
  SK: "斯洛伐克",
  SI: "斯洛文尼亚",
  HR: "克罗地亚",
  EE: "爱沙尼亚",
  LT: "立陶宛",
  LV: "拉脱维亚",
  MD: "摩尔多瓦",
  MK: "北马其顿",
  AL: "阿尔巴尼亚",
  // 中东/非洲
  IL: "以色列",
  AE: "阿联酋",
  SA: "沙特阿拉伯",
  QA: "卡塔尔",
  KW: "科威特",
  IQ: "伊拉克",
  EG: "埃及",
  ZA: "南非",
  NG: "尼日利亚",
  KE: "肯尼亚",
  MA: "摩洛哥",
  TN: "突尼斯",
  TG: "多哥",
  // 大洋洲
  AU: "澳大利亚",
  NZ: "新西兰",
  // 兜底
  OTHER: "其他地区",
};

/** 地区代码 → 中文名（未收录返回原码大写，保证任何代码都有反馈） */
export function regionName(code: string): string {
  const c = code.trim().toUpperCase();
  return REGION_NAMES[c] || c || "未知地区";
}

/** 系统内置策略组的友好名（与 GroupSidebar 的 getGroupTypeLabel 一致） */
const SYSTEM_GROUP_NAMES: Record<string, string> = {
  proxy: "主选择器",
  auto: "自动优选",
  // balance 组左侧显示为「负载均衡」，右侧徽标保留为「节点聚合」
  balance: "负载均衡",
};

/**
 * 策略组 tag → 友好显示名
 *
 * - "AE-auto" → "阿联酋 · 自动优选"（地区组，2026-10-16 前直接显示裸 tag）
 * - proxy / auto / balance → 系统组中文名
 * - custom-xxx / custom:xxx → "自定义-xxx"
 * - 普通节点名原样返回
 */
export function groupDisplayName(tag: string): string {
  const sys = SYSTEM_GROUP_NAMES[tag];
  if (sys) return sys;
  const m = /^([A-Za-z]{2})-auto$/.exec(tag.trim());
  if (m) return `${regionName(m[1])} · 自动优选`;
  const customMatch = /^custom[:-](.+)$/.exec(tag.trim());
  if (customMatch) return `自定义-${customMatch[1]}`;
  return tag;
}
