import { invoke } from "@tauri-apps/api/core";
import { inTauri } from "./platform";

export type CapPeriod = "daily" | "monthly";

/** «سقف مصرف»: a limit on this computer's VPN traffic. */
export interface DataCap {
  on: boolean;
  period: CapPeriod;
  limitMib: number;
  /** Disconnect at the limit (otherwise only notify). */
  stop: boolean;
}

export interface CapView {
  cap: DataCap;
  usedBytes: number;
  limitBytes: number;
  /** YYYY-MM-DD, the period's first day. */
  periodStart: string;
}

function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!inTauri) return Promise.reject("این کار فقط داخل برنامه‌ی GeekVPN انجام می‌شود.");
  return invoke<T>(cmd, args);
}

export const dataCap = {
  view: () => call<CapView>("cap_view"),
  set: (cap: DataCap) => call<CapView>("cap_set", { cap }),
};

/** 0…1 of the limit used, and the tone the bar takes. */
export function capProgress(v: Pick<CapView, "usedBytes" | "limitBytes">): { ratio: number; tone: "ok" | "warn" | "bad" } {
  const ratio = v.limitBytes > 0 ? Math.min(1, v.usedBytes / v.limitBytes) : 0;
  return { ratio, tone: ratio >= 1 ? "bad" : ratio >= 0.8 ? "warn" : "ok" };
}

/** A limit typed in GB ("1.5") as whole MiB, or null when it is not one. */
export function parseGib(text: string): number | null {
  const t = text.trim().replace(/[۰-۹]/g, (d) => String("۰۱۲۳۴۵۶۷۸۹".indexOf(d))).replace("٫", ".");
  if (!/^\d+(\.\d+)?$/.test(t)) return null;
  const mib = Math.round(Number(t) * 1024);
  return mib >= 1 && mib <= 10 * 1024 * 1024 ? mib : null;
}
