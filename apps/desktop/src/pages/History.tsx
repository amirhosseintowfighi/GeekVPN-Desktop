import { useEffect, useMemo, useState } from "react";
import { Badge, Button, Hair } from "../design-system/controls";
import { EmptyState } from "../design-system/layout";
import { sizeFa } from "../lib/account";
import { errorText } from "../lib/auth";
import { faDigits } from "../lib/fa";
import { plainName } from "../lib/format";
import { duration, END_FA, history, historySummary, type HistoryEntry } from "../lib/history";

const ROUTE_FA = { smart: "هوشمند", global: "سراسری", direct: "مستقیم" } as const;

function when(ms: number): string {
  return new Date(ms).toLocaleString("fa-IR", { month: "long", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function Figure({ label, value, unit }: { label: string; value: string; unit?: string }) {
  return (
    <div className="flex min-w-0 flex-1 basis-0 flex-col gap-1 py-3">
      <span className="micro text-[9px] tracking-[0.2em]">{label}</span>
      <span className="text-[24px] font-extrabold leading-tight">
        {value} {unit && <span className="text-[13px] font-normal text-ink-2">{unit}</span>}
      </span>
    </div>
  );
}

/** «تاریخچه‌ی اتصال»: the last hundred connections of this computer. */
export function ConnectionHistory() {
  const [list, setList] = useState<HistoryEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const load = () => void history.list().then(setList, (e) => setError(errorText(e)));
    load();
    const off = history.onChange(load);
    return () => void off.then((f) => f());
  }, []);

  const sum = useMemo(() => historySummary(list ?? []), [list]);

  if (error) {
    return (
      <p role="alert" className="m-0 text-[13px] text-bad">
        {error}
      </p>
    );
  }
  if (list === null) return <p className="m-0 text-[13px] text-ink-2">در حال خواندن…</p>;
  if (list.length === 0) {
    return <EmptyState icon="chart" title="هنوز اتصالی ثبت نشده" text="هر بار که VPN قطع شود، سرور، مدت، حجم و دلیل قطع اینجا می‌آید." />;
  }
  const total = sizeFa(sum.bytes);
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3">
      <div className="flex items-center gap-3.5 border-y border-hair">
        <Figure label="Sessions" value={faDigits(sum.count)} unit="اتصال" />
        <Hair vertical />
        <Figure label="Time" value={faDigits(duration(sum.ms))} />
        <Hair vertical />
        <Figure label="Traffic" value={total.value} unit={total.unit} />
        <Button kind="clear" height={36} onClick={() => void history.clear().then(() => setList([]), (e) => setError(errorText(e)))}>
          پاک کردن
        </Button>
      </div>
      <ul aria-label="اتصال‌های اخیر" className="m-0 flex min-h-0 flex-1 list-none flex-col overflow-y-auto p-0 pe-1 [scrollbar-width:thin]">
        {list.map((e) => {
          const down = sizeFa(e.down);
          const up = sizeFa(e.up);
          return (
            <li key={`${e.startedMs}-${e.endedMs}`} className="flex items-center gap-3 border-b border-hair py-2.5 last:border-b-0">
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="truncate text-sm font-bold">{plainName(e.serverName) || e.serverName}</span>
                <span className="text-[11px] text-ink-2">
                  {when(e.startedMs)} · {faDigits(duration(e.endedMs - e.startedMs))} · {e.mode === "tun" ? "TUN" : "پروکسی سیستم"} · {ROUTE_FA[e.route]}
                </span>
                {e.message && <span className="line-clamp-2 text-[11px] leading-[1.7] text-bad">{e.message}</span>}
              </span>
              <span className="flex shrink-0 flex-col items-end gap-0.5 text-[11px] text-ink-2">
                <span>
                  ↓ {down.value} {down.unit}
                </span>
                <span>
                  ↑ {up.value} {up.unit}
                </span>
              </span>
              <Badge tone={e.end === "failed" ? "bad" : e.end === "manual" ? "link" : "warn"}>{END_FA[e.end]}</Badge>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
