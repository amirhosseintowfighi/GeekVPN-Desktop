import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router";
import { Button, Hair, Segmented, Switch } from "../design-system/controls";
import { CardTitle, PageHeader } from "../design-system/layout";
import { capProgress, dataCap, parseGib, type CapPeriod, type CapView, type DataCap } from "../lib/cap";
import { field } from "./Payment";
import { sizeFa, usage, usageSummary, type DayUsage } from "../lib/account";
import { errorText } from "../lib/auth";
import { faDigits } from "../lib/fa";
import { useTunnel } from "../lib/TunnelContext";

const RANGES = [
  { value: "7", label: "۷ روز" },
  { value: "30", label: "۳۰ روز" },
] as const;

function dayLabel(day: string): string {
  return new Date(`${day}T12:00:00`).toLocaleDateString("fa-IR", { month: "long", day: "numeric" });
}

/** One figure of the hairline strip (Desktop-Usage). */
function Stat({ label, bytes, sub }: { label: string; bytes?: number; sub?: string }) {
  const s = bytes === undefined ? null : sizeFa(bytes);
  return (
    <div className="flex min-w-0 flex-1 basis-0 flex-col gap-1 py-3">
      <span className="micro text-[9px] tracking-[0.2em]">{label}</span>
      <span className="text-[28px] font-extrabold leading-tight">
        {s ? s.value : sub} {s && <span className="text-[13px] font-normal text-ink-2">{s.unit}</span>}
      </span>
      {s && sub && <span className="text-[11px] text-ink-2">{sub}</span>}
    </div>
  );
}

function Chart({ days }: { days: DayUsage[] }) {
  const W = 760;
  const H = 260;
  const pad = 36;
  const max = Math.max(...days.map((d) => d.bytes), 1);
  // A round top in the unit the biggest day is shown in.
  const unit = max >= 1024 ** 3 ? 1024 ** 3 : 1024 ** 2;
  const top = Math.max(1, Math.ceil(max / unit));
  const bw = (W - pad) / Math.max(days.length, 1);
  const y = (v: number) => H - 24 - ((H - 40) * v) / (top * unit);
  const grid = [0, 0.25, 0.5, 0.75, 1].map((g) => g * top);
  const every = days.length > 10 ? 5 : 1;
  return (
    <svg direction="ltr" role="img" aria-label={`مصرف روزانه‌ی ${faDigits(days.length)} روز اخیر`} viewBox={`0 0 ${W} ${H}`} className="block h-auto w-full">
      {grid.map((g) => (
        <g key={g}>
          <line x1={pad} x2={W} y1={y(g * unit)} y2={y(g * unit)} className="stroke-hair" strokeWidth={1} />
          <text x={0} y={y(g * unit) + 4} fontSize={11} textAnchor="start" direction="ltr" className="fill-ink-2 font-num">
            {Number(g.toFixed(1))} {unit === 1024 ** 3 ? "GB" : "MB"}
          </text>
        </g>
      ))}
      {days.map((d, i) => {
        // Right to left: today on the left edge, as the design reads in RTL.
        const x = W - (i + 1) * bw + 3;
        const h = Math.max(0, H - 24 - y(d.bytes));
        const peak = d.bytes === max && d.bytes > 0;
        return (
          <g key={d.day}>
            <rect x={x} y={H - 24 - h} width={Math.max(bw - 6, 2)} height={h} rx={4} className={peak ? "fill-white" : "fill-[#3D6BFF]"}>
              <title>{`${dayLabel(d.day)}: ${sizeFa(d.bytes).value} ${sizeFa(d.bytes).unit}`}</title>
            </rect>
            {i % every === 0 && (
              <text x={W - (i + 0.5) * bw} y={H - 6} fontSize={11} textAnchor="middle" className="fill-ink-2">
                {dayLabel(d.day)}
              </text>
            )}
          </g>
        );
      })}
    </svg>
  );
}

const PERIODS = [
  { value: "daily", label: "روزانه" },
  { value: "monthly", label: "ماهانه" },
] as const satisfies readonly { value: CapPeriod; label: string }[];

const BAR: Record<"ok" | "warn" | "bad", string> = { ok: "bg-[#3D6BFF]", warn: "bg-warn", bad: "bg-bad" };

/** «سقف مصرف»: a daily or monthly limit on this computer's VPN traffic. */
function CapCard() {
  const [v, setV] = useState<CapView | null>(null);
  const [gib, setGib] = useState("");
  const [error, setError] = useState<string | null>(null);

  const run = (p: Promise<CapView>) =>
    p.then(
      (x) => {
        setV(x);
        setError(null);
      },
      (e) => setError(errorText(e)),
    );
  useEffect(() => {
    void run(dataCap.view());
    // The used figure moves while connected.
    const t = setInterval(() => void dataCap.view().then(setV, () => {}), 10_000);
    return () => clearInterval(t);
  }, []);
  useEffect(() => {
    if (v) setGib(String(Number((v.cap.limitMib / 1024).toFixed(2))));
  }, [v?.cap.limitMib]);

  if (!v) return error ? <span className="text-[12px] text-bad">{error}</span> : null;
  const save = (patch: Partial<DataCap>) => void run(dataCap.set({ ...v.cap, ...patch }));
  const mib = parseGib(gib);
  const { ratio, tone } = capProgress(v);
  const used = sizeFa(v.usedBytes);
  const limit = sizeFa(v.limitBytes);
  const periodFa = v.cap.period === "daily" ? "امروز" : "این ماه";

  return (
    <section aria-label="سقف مصرف" className="glass-milk flex flex-col gap-3 rounded-[22px] p-4">
      <div className="flex items-center gap-3">
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-sm font-bold">سقف مصرف</span>
          <span className="text-[11px] leading-[1.7] text-ink-2">
            {v.cap.on
              ? `${periodFa}: ${used.value} ${used.unit} از ${limit.value} ${limit.unit}${v.cap.stop ? " · با پر شدن، VPN قطع می‌شود" : " · با پر شدن فقط خبر می‌دهد"}`
              : "حدی برای حجم VPN همین کامپیوتر بگذار؛ در ۸۰٪ و در سقف خبر می‌دهد"}
          </span>
        </span>
        <Switch label="سقف مصرف" checked={v.cap.on} onChange={(on) => save({ on })} />
      </div>
      {v.cap.on && (
        <>
          <div className="h-2 overflow-hidden rounded-full bg-white/10" role="progressbar" aria-label="مصرف از سقف" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(ratio * 100)}>
            <div className={`h-full rounded-full ${BAR[tone]}`} style={{ width: `${Math.max(ratio * 100, ratio > 0 ? 2 : 0)}%` }} />
          </div>
          <div className="flex flex-wrap items-end gap-3">
            <div className="w-[180px]">
              <Segmented label="دوره‌ی سقف" options={PERIODS} value={v.cap.period} onChange={(period) => save({ period })} height={40} />
            </div>
            <label className="flex w-[150px] flex-col gap-1.5 text-xs text-ink-2">
              سقف (گیگابایت)
              <input dir="ltr" inputMode="decimal" value={gib} onChange={(e) => setGib(e.target.value)} placeholder="2" className={`${field} font-num`} />
            </label>
            <Button kind="soft" height={46} disabled={mib === null || mib === v.cap.limitMib} onClick={() => mib !== null && save({ limitMib: mib })}>
              ذخیره
            </Button>
            <span className="flex items-center gap-2 pb-2.5 text-[12px] text-ink-2">
              <Switch label="قطع VPN با پر شدن سقف" checked={v.cap.stop} onChange={(stop) => save({ stop })} />
              قطع VPN با پر شدن سقف
            </span>
          </div>
          {mib === null && <span className="text-[11px] text-bad">یک عدد بزرگ‌تر از صفر بنویس، مثل ۱.۵</span>}
        </>
      )}
      {error && (
        <span role="alert" className="text-[12px] text-bad">
          {error}
        </span>
      )}
    </section>
  );
}

/** Desktop-Usage: this computer's own VPN traffic, or a service's (all its devices). */
export function Usage() {
  const { view } = useTunnel();
  const [params] = useSearchParams();
  const services = (view?.sources ?? []).flatMap((s) => (s.kind === "account" ? [s] : []));
  const [source, setSource] = useState<string>(params.get("service") ?? "here");
  const [range, setRange] = useState<"7" | "30">("30");
  const [days, setDays] = useState<DayUsage[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const service = services.find((s) => s.subscriptionId === source) ?? null;

  useEffect(() => {
    setDays(null);
    setError(null);
    const n = Number(range);
    // Newest first for the chart's right-to-left order.
    const done = (d: DayUsage[]) => setDays([...d].reverse());
    if (source === "here") {
      usage.local(n).then(done, (e) => setError(errorText(e)));
    } else {
      usage.service(source, n).then(
        (d) => done(d.map((x) => ({ day: x.day, bytes: x.usedMib * 1024 * 1024 }))),
        (e) => setError(errorText(e)),
      );
    }
  }, [source, range]);

  const sum = useMemo(() => usageSummary(days ?? []), [days]);
  const remaining = service && service.quotaGib !== null ? Math.max(0, service.quotaGib - service.usedGib) * 1024 ** 3 : undefined;

  return (
    <div className="flex min-w-0 flex-1 flex-col gap-3.5">
      <PageHeader
        micro="Usage"
        title="مصرف داده"
        subtitle={source === "here" ? "تاریخچه‌ی این کامپیوتر روی همین‌جا ساخته می‌شود و ۴۵ روز می‌ماند" : "از سرور: همه‌ی دستگاه‌های این سرویس با هم"}
      />
      {services.length > 0 && (
        <div role="radiogroup" aria-label="مصرف کدام" className="flex flex-wrap gap-2">
          {[{ id: "here", name: "این کامپیوتر" }, ...services.map((s) => ({ id: s.subscriptionId, name: s.name }))].map((o) => (
            <button
              key={o.id}
              type="button"
              role="radio"
              aria-checked={source === o.id}
              onClick={() => setSource(o.id)}
              className={`h-9 rounded-full px-4 text-[13px] ${source === o.id ? "bg-white font-extrabold text-navy" : "glass-milk font-bold"}`}
            >
              {o.name}
            </button>
          ))}
        </div>
      )}
      <div className="flex gap-3.5 border-y border-hair">
        <Stat label={`${range} days`} bytes={sum.total} />
        <Hair vertical />
        <Stat label="Daily avg" bytes={sum.average} />
        <Hair vertical />
        <Stat label="Peak day" bytes={sum.peak?.bytes ?? 0} sub={sum.peak ? dayLabel(sum.peak.day) : undefined} />
        {remaining !== undefined && (
          <>
            <Hair vertical />
            <Stat label="Service left" bytes={remaining} sub={`از ${faDigits(service!.quotaGib!)} گیگ`} />
          </>
        )}
      </div>
      {source === "here" && <CapCard />}
      <div className="flex min-h-0 flex-1 flex-col gap-3">
        <CardTitle
          title="مصرف روزانه"
          subtitle={source === "here" ? "ترافیک VPN همین کامپیوتر · سهم دستگاه‌های دیگر در آن نیست" : "روزها به وقت تهران"}
          actions={
            <div className="w-[180px]">
              <Segmented label="بازه" options={RANGES} value={range} onChange={setRange} height={38} />
            </div>
          }
        />
        {error ? (
          <p role="alert" className="m-0 text-[13px] text-bad">
            {error}
          </p>
        ) : days === null ? (
          <p className="m-0 text-[13px] text-ink-2">در حال خواندن…</p>
        ) : sum.total === 0 ? (
          <p className="m-0 p-6 text-center text-[13px] leading-[1.9] text-ink-2">
            {source === "here" ? "در این بازه از این کامپیوتر ترافیکی از VPN رد نشده." : "در این بازه مصرفی برای این سرویس ثبت نشده."}
          </p>
        ) : (
          <Chart days={days} />
        )}
      </div>
    </div>
  );
}
