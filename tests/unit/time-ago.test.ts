import { describe, it, expect } from "vitest";
import { formatTimeAgo } from "@/utils/format";

// 固定 now，避免依赖测试机时钟
const T = 1_760_000_000_000;
const MIN = 60_000;
const HOUR = 3_600_000;
const DAY = 86_400_000;

describe("formatTimeAgo", () => {
  it("1 分钟内记「刚刚」", () => {
    expect(formatTimeAgo(T - 30_000, T)).toBe("刚刚");
    expect(formatTimeAgo(T, T)).toBe("刚刚");
  });

  it("1 小时内按分钟", () => {
    expect(formatTimeAgo(T - 5 * MIN, T)).toBe("5 分钟前");
    expect(formatTimeAgo(T - 59 * MIN - 59_000, T)).toBe("59 分钟前");
  });

  it("1 天内按小时", () => {
    expect(formatTimeAgo(T - 3 * HOUR, T)).toBe("3 小时前");
    expect(formatTimeAgo(T - 23 * HOUR - 59 * MIN, T)).toBe("23 小时前");
  });

  it("30 天内按天", () => {
    expect(formatTimeAgo(T - 2 * DAY, T)).toBe("2 天前");
    expect(formatTimeAgo(T - 29 * DAY, T)).toBe("29 天前");
  });

  it("超过 30 天给绝对日期，不给「N 天前」", () => {
    // 「50 天前」仍让人以为在近期；绝对日期更可核查
    const out = formatTimeAgo(T - 60 * DAY, T);
    expect(out).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  });

  it("阈值处切换单位，不出现 0 分钟前 / 0 小时前", () => {
    expect(formatTimeAgo(T - 60 * MIN + 1000, T)).toBe("59 分钟前");
    expect(formatTimeAgo(T - 60 * MIN, T)).toBe("1 小时前");
    expect(formatTimeAgo(T - DAY + 1000, T)).toBe("23 小时前");
    expect(formatTimeAgo(T - DAY, T)).toBe("1 天前");
    expect(formatTimeAgo(T - 30 * DAY + 1000, T)).toBe("29 天前");
    expect(formatTimeAgo(T - 30 * DAY, T)).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  });

  it("未测/非法时间戳返回空串，由调用方省略", () => {
    expect(formatTimeAgo(0, T)).toBe("");
    expect(formatTimeAgo(-1, T)).toBe("");
    expect(formatTimeAgo(Number.NaN, T)).toBe("");
    expect(formatTimeAgo(T, Number.NaN)).toBe("");
  });

  it("来自未来的时间戳（时钟偏差）返回空串", () => {
    // 绝不能输出「-3 分钟前」这种看起来像数据的垃圾
    expect(formatTimeAgo(T + 5 * MIN, T)).toBe("");
  });
});
