import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { inTauri } from "./platform";
import type { Mode, Route } from "./servers";

export type HistoryEnd = "manual" | "timer" | "cap" | "network" | "failed";

/** One ended connection of «تاریخچه‌ی اتصال». */
export interface HistoryEntry {
  serverName: string;
  startedMs: number;
  endedMs: number;
  up: number;
  down: number;
  mode: Mode;
  route: Route;
  end: HistoryEnd;
  message: string | null;
}

function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!inTauri) return Promise.reject("این کار فقط داخل برنامه‌ی GeekVPN انجام می‌شود.");
  return invoke<T>(cmd, args);
}

export const history = {
  list: () => call<HistoryEntry[]>("history_list"),
  clear: () => call<void>("history_clear"),
  onChange: (f: () => void): Promise<UnlistenFn> => (inTauri ? listen("history://changed", () => f()) : Promise.resolve(() => {})),
};

export const END_FA: Record<HistoryEnd, string> = {
  manual: "قطع دستی",
  timer: "قطع خودکار (تایمر)",
  cap: "سقف مصرف",
  network: "شبکه‌ی امن",
  failed: "خطا",
};

/** "2:05:09" or "5:09" or "0:42". */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${sec}` : `${m}:${sec}`;
}

/** Totals over the list: how many, how long, how much. */
export function historySummary(list: HistoryEntry[]) {
  return list.reduce(
    (a, e) => ({ count: a.count + 1, ms: a.ms + Math.max(0, e.endedMs - e.startedMs), bytes: a.bytes + Math.max(0, e.up) + Math.max(0, e.down) }),
    { count: 0, ms: 0, bytes: 0 },
  );
}
