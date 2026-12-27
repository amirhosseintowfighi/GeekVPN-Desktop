import { describe, expect, it } from "vitest";
import { faDigits } from "./fa";
import { ago, bytes, countryCode, daysLeft, elapsed, plainName, speed } from "./format";
import { maskIp } from "./privacy";
import { sparkPath } from "./spark";
import { NAV, shortcutAction, shortcutTarget } from "./nav";

const key = (code: string, mods: Partial<Record<"ctrlKey" | "metaKey" | "altKey" | "shiftKey", boolean>> = {}) => ({
  code,
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
});

describe("faDigits", () => {
  it("turns digits and the decimal point Persian", () => {
    expect(faDigits("12.4")).toBe("۱۲٫۴");
    expect(faDigits(1011788123)).toBe("۱۰۱۱۷۸۸۱۲۳");
  });
});

describe("shortcutAction", () => {
  it("maps Ctrl+T to a test and Ctrl+U to an update", () => {
    expect(shortcutAction(key("KeyT", { ctrlKey: true }), false)).toBe("test");
    expect(shortcutAction(key("KeyU", { metaKey: true }), true)).toBe("refresh");
    expect(shortcutAction(key("KeyT", { ctrlKey: true, shiftKey: true }), false)).toBeNull();
    expect(shortcutAction(key("KeyT"), false)).toBeNull();
  });
});

describe("shortcutTarget", () => {
  it("maps Ctrl+n to the nth sidebar item", () => {
    expect(shortcutTarget(key("Digit1", { ctrlKey: true }), false)).toBe("/");
    expect(shortcutTarget(key("Digit9", { ctrlKey: true }), false)).toBe(NAV[8]!.path);
  });
  it("uses ⌘ on macOS and ignores Ctrl there", () => {
    expect(shortcutTarget(key("Digit2", { metaKey: true }), true)).toBe("/servers");
    expect(shortcutTarget(key("Digit2", { ctrlKey: true }), true)).toBeNull();
  });
  it("ignores other keys and extra modifiers", () => {
    expect(shortcutTarget(key("KeyA", { ctrlKey: true }), false)).toBeNull();
    expect(shortcutTarget(key("Digit1", { ctrlKey: true, shiftKey: true }), false)).toBeNull();
    expect(shortcutTarget(key("Digit1"), false)).toBeNull();
  });
});

describe("format", () => {
  it("writes speeds the way the design does", () => {
    expect(speed(2.48 * 1024 * 1024)).toEqual({ value: "2.48", unit: "MB/s" });
    expect(speed(312 * 1024)).toEqual({ value: "312", unit: "KB/s" });
    expect(speed(0)).toEqual({ value: "0", unit: "B/s" });
  });
  it("counts connection time and days left", () => {
    expect(elapsed(0, (12 * 60 + 48) * 1000)).toBe("00:12:48");
    expect(daysLeft("2026-10-27T00:00:00Z", Date.parse("2026-09-29T00:00:00Z"))).toBe(28);
    expect(daysLeft(null, 0)).toBeNull();
  });
  it("reads the country from a flag emoji", () => {
    expect(countryCode("🇩🇪 Germany")).toBe("DE");
    expect(plainName("🇩🇪 Germany")).toBe("Germany");
    expect(countryCode("tunnel-1")).toBe("TU");
  });
});

describe("connection figures", () => {
  it("bytes and age read as the Connections table writes them", () => {
    expect(bytes(610)).toBe("610 B");
    expect(bytes(1311)).toBe("1.28 KB");
    expect(bytes(2.31 * 1024 * 1024)).toBe("2.31 MB");
    const now = Date.parse("2026-09-30T10:00:00Z");
    expect(ago("2026-09-30T09:59:55Z", now)).toBe("همین الان");
    expect(ago("2026-09-30T09:55:00Z", now)).toBe("5 دقیقه پیش");
  });
});

import { customVolume, durationLabel, planGrid, termGib, sizeFa, toman, usageSummary, type Storefront } from "./account";
import { percent } from "../pages/Referral";

describe("shop", () => {
  const plan = (planId: string, durationDays: number, quotaGib: number | null, isFeatured = false) => ({
    planId,
    nameFa: planId,
    planType: "volume",
    durationDays,
    price: 1000,
    compareAtPrice: null,
    quotaGib,
    dailyQuotaGib: null,
    deviceLimit: 2,
    badgeFa: null,
    isFeatured,
    descriptionFa: null,
  });
  const product = (tier: string, plans: ReturnType<typeof plan>[]) => ({
    productId: tier,
    tier,
    nameFa: tier,
    taglineFa: null,
    descriptionFa: null,
    featuresFa: [],
    badgeFa: null,
    isFeatured: false,
    plans,
  });
  const store: Storefront = {
    categories: [
      { categoryId: "c", nameFa: "c", icon: null, products: [product("direct", [plan("a", 30, 40), plan("b", 30, null), plan("c", 90, 20), plan("d", 30, 10)]), product("tunnel", [])] },
      { categoryId: "e", nameFa: "e", icon: null, products: [product("elite", [plan("x", 30, 50)])] },
    ],
    walletBalance: 0,
    loyaltyTier: "bronze",
    isFirstPurchase: true,
  };

  it("offers only categories that have plans, durations in order, volumes smallest first with unlimited last", () => {
    const g = planGrid(store);
    expect(g.kinds).toEqual(["c", "e"]);
    expect(g.durations("c")).toEqual([30, 90]);
    expect(g.volumes("c", 30).map((p) => p.planId)).toEqual(["d", "a", "b"]);
    expect(planGrid(null).kinds).toEqual([]);
  });

  it("names the service type as the bot's category and pools every product's volumes", () => {
    // One category, its volumes sold as separate products of one tier - the
    // shop that showed a single volume.
    const shop: Storefront = {
      ...store,
      categories: [
        {
          categoryId: "eu",
          nameFa: "اروپا",
          icon: null,
          products: [product("direct", [plan("v100", 30, 100)]), product("direct", [plan("v10", 30, 10)]), product("direct", [plan("v20", 30, 20)])],
        },
      ],
    };
    const g = planGrid(shop);
    expect(g.kinds.map(g.label)).toEqual(["اروپا"]);
    expect(g.volumes("eu", 30).map((p) => p.planId)).toEqual(["v10", "v20", "v100"]);
    expect(g.tierOf("eu")).toBe("direct");
  });

  it("finds the category of a renewed service by name, then by tier", () => {
    const g = planGrid(store);
    expect(g.kindFor("e", null)).toBe("e");
    expect(g.kindFor(null, "elite")).toBe("e");
    expect(g.kindFor("gone", null)).toBeNull();
  });

  it("writes money, durations and shares in Persian", () => {
    expect(toman(150000)).toBe("۱۵۰٬۰۰۰");
    expect(durationLabel(90)).toBe("۳ ماهه");
    expect(durationLabel(45)).toBe("۴۵ روزه");
    expect(percent(1000)).toBe("٪۱۰");
    expect(percent(250)).toBe("٪۲٫۵");
  });
});

describe("usage", () => {
  it("sums, averages and finds the busiest day", () => {
    const s = usageSummary([
      { day: "2026-09-28", bytes: 0 },
      { day: "2026-09-29", bytes: 3 * 1024 ** 3 },
      { day: "2026-09-30", bytes: 1024 ** 3 },
    ]);
    expect(s.total).toBe(4 * 1024 ** 3);
    expect(s.peak?.day).toBe("2026-09-29");
    expect(usageSummary([{ day: "x", bytes: 0 }]).peak).toBeNull();
  });

  it("sizes in Persian units", () => {
    expect(sizeFa(46.6 * 1024 ** 3)).toEqual({ value: "۴۶٫۶", unit: "گیگ" });
    expect(sizeFa(1.55 * 1024 ** 3)).toEqual({ value: "۱٫۵۵", unit: "گیگ" });
    expect(sizeFa(312 * 1024 ** 2)).toEqual({ value: "۳۱۲", unit: "مگ" });
    expect(sizeFa(0)).toEqual({ value: "۰", unit: "مگ" });
  });
});

import { noteLines } from "./update";

describe("update notes", () => {
  it("reads Markdown bullets and headings as plain lines", () => {
    expect(noteLines("## What's new\n- **Faster** scanner\n* Kill Switch fix\n\n1. Split tunnel on macOS")).toEqual([
      "What's new",
      "Faster scanner",
      "Kill Switch fix",
      "Split tunnel on macOS",
    ]);
  });
});

describe("customVolume", () => {
  const p = (id: string, q: number | null, days = 30, planType = "traffic") => ({ planId: id, planType, quotaGib: q, durationDays: days });

  it("starts at the term's smallest monthly package and names it to the server", () => {
    expect(customVolume([p("a", 10), p("b", 20)])).toEqual({ floor: 10, anchor: p("a", 10) });
    expect(customVolume([p("q", 30, 90)])?.floor).toBe(10);
  });

  it("is not offered where nothing is sold by volume", () => {
    expect(customVolume([p("u", null, 30, "unlimited")])).toBeNull();
  });

  it("carries the monthly volume into every month of the term", () => {
    expect(termGib(35, 90)).toBe(105);
  });
});

import { withDelay, type ServerView } from "./servers";

describe("withDelay", () => {
  const s = (id: string, delayMs: number | null, favorite = false) => ({ id, delayMs, favorite }) as ServerView;
  const ids = (l: ServerView[]) => l.map((x) => x.id).join(",");

  it("re-ranks as results land when sorting by ping", () => {
    const list = [s("a", null), s("b", null), s("c", null)];
    let l = withDelay(list, "c", 120, true);
    expect(ids(l)).toBe("c,a,b");
    l = withDelay(l, "a", 300, true);
    expect(ids(l)).toBe("c,a,b");
    l = withDelay(l, "b", 50, true);
    expect(ids(l)).toBe("b,c,a");
  });

  it("keeps starred servers on top and failures last", () => {
    const l = withDelay([s("a", 80), s("b", null, true), s("c", 40)], "c", -1, true);
    expect(ids(l)).toBe("b,a,c");
  });

  it("only updates the number in subscription order", () => {
    const l = withDelay([s("a", null), s("b", null)], "b", 10, false);
    expect(ids(l)).toBe("a,b");
    expect(l[1]?.delayMs).toBe(10);
  });
});

import { metaLines } from "./servers";

describe("metaLines", () => {
  const G = 1024 ** 3;
  it("says traffic and days left", () => {
    expect(metaLines({ upload: 0.5 * G, download: 24 * G, total: 200 * G, expire: 10 * 86400 }, 0)).toEqual(["۲۴٫۵ از ۲۰۰ گیگ", "۱۰ روز مانده"]);
  });
  it("handles unlimited, expired and nothing", () => {
    expect(metaLines({ download: 3 * G, expire: 5 }, 100)).toEqual(["۳ گیگ مصرف · بدون محدودیت حجم", "منقضی شده"]);
    expect(metaLines(null)).toEqual([]);
    expect(metaLines({ title: "x" })).toEqual([]);
  });
});

import { capProgress, parseGib } from "./cap";
import { duration, historySummary, type HistoryEntry } from "./history";

describe("data cap", () => {
  it("reads a limit typed in GB, Persian digits included", () => {
    expect(parseGib("2")).toBe(2048);
    expect(parseGib("۱.۵")).toBe(1536);
    expect(parseGib("0")).toBeNull();
    expect(parseGib("abc")).toBeNull();
  });
  it("warns from 80% and is full at the limit", () => {
    expect(capProgress({ usedBytes: 10, limitBytes: 100 }).tone).toBe("ok");
    expect(capProgress({ usedBytes: 80, limitBytes: 100 }).tone).toBe("warn");
    expect(capProgress({ usedBytes: 150, limitBytes: 100 })).toEqual({ ratio: 1, tone: "bad" });
  });
});

describe("connection history", () => {
  it("formats a session's length and sums the list", () => {
    expect(duration(42_000)).toBe("0:42");
    expect(duration(7_509_000)).toBe("2:05:09");
    const e = (startedMs: number, endedMs: number): HistoryEntry => ({ serverName: "s", startedMs, endedMs, up: 1, down: 2, mode: "proxy", route: "smart", end: "manual", message: null });
    expect(historySummary([e(0, 1000), e(5000, 8000)])).toEqual({ count: 2, ms: 4000, bytes: 6 });
  });
});

describe("sparkPath", () => {
  it("puts the newest sample at the right edge and the peak at the top", () => {
    expect(sparkPath([0, 100], 3, 100, 40, 10)?.line).toBe("M50 40L100 0");
    expect(sparkPath([0, 100], 3, 100, 40, 10)?.area).toBe("M50 40L100 0L100 40L50 40Z");
  });
  it("keeps idle traffic flat and old samples out", () => {
    expect(sparkPath([5, 5], 2, 100, 40, 1000)?.line).toBe("M0 39.8L100 39.8");
    expect(sparkPath([9999, 0, 10], 2, 100, 40, 10)?.line).toBe("M0 40L100 0");
  });
  it("draws nothing from a single sample", () => {
    expect(sparkPath([1], 60, 100, 40, 1)).toBeNull();
  });
});

describe("maskIp", () => {
  it("leaves no digit of the address", () => {
    expect(maskIp("203.0.113.7")).toBe("•••.•••.•••.•••");
    expect(maskIp("2001:db8::1")).not.toMatch(/[0-9a-f]/);
  });
});
