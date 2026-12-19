import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { windowName } from "./copy";
import { t } from "./i18n";
import { accountId, figure, headlineWindow, percentText, type ProviderUsage, type ExtensionMetric } from "./model";
import type { AppSettings, CurveSpan } from "./settings";
import { intlLocale } from "./spend";

interface Point { at: number; used: number; cycle: number }
export const spans: Record<CurveSpan, string> = { currentWindow: "Current window", day: "24 hours", week: "7 days" };

export function curveWindow(usage: ProviderUsage, settings: AppSettings) {
  const id = accountId(usage.account);
  return usage.windows.find(w => w.id === settings.quotaCurveWindows?.[id]) ?? headlineWindow(usage, settings.pinnedWindows[id]);
}

export function QuotaCurve({ usage, settings, compact = false }: {
  usage: ProviderUsage; settings: AppSettings; compact?: boolean;
}) {
  const id = accountId(usage.account);
  const limit = curveWindow(usage, settings);
  const windowId = limit?.id;
  const choice = settings.quotaCurveSpans?.[id];
  const span = spans[choice] ? choice : "currentWindow";
  const key = JSON.stringify([id, windowId, span]);
  const [result, setResult] = useState<{ key: string; points: Point[] }>();
  useEffect(() => {
    let active = true;
    if (!windowId || !usage.observedAt) { setResult(undefined); return; }
    void invoke<Point[]>("quota_series", { id, windowId, span }).then(points => {
      if (active) setResult({ key, points: points ?? [] });
    }).catch(() => { if (active) setResult(undefined); });
    return () => { active = false; };
  }, [key, id, windowId, span, usage.observedAt, limit?.usedFraction]);
  if (!limit) return null;
  const points = result?.key === key ? result.points : [];
  const first = points[0], last = points[points.length - 1];
  const drawable = points.some((p, i) => i > 0 && p.cycle === points[i - 1].cycle && p.at > points[i - 1].at);
  if (compact && !drawable) return null;
  const remaining = settings.showsRemaining;
  const end = !last ? 0 : span === "currentWindow" ? last.at : Math.max(last.at, Date.now());
  const start = !first ? 0 : span === "currentWindow" ? first.at : end - (span === "day" ? 1 : 7) * 86_400_000;
  const title = compact ? t(spans[span]) + " · " + windowName(limit) : windowName(limit);
  const readout = (p?: Point) => t(remaining ? "%@ Left" : "%@ Used", p ? figure(remaining ? 1 - p.used : p.used) + "%" : percentText(limit, remaining));
  return <HistoryChart key={key} {...{ title, points, start, end, compact, drawable, readout }} label={windowName(limit) + " · " + t(spans[span])}
    y={p => (remaining ? p.used : 1 - p.used) * 100} />;
}

export function ExtensionMetrics({ metrics, compact = false }: { metrics: ExtensionMetric[]; compact?: boolean }) {
  let lines = 0;
  return <>{metrics.map(metric => {
    const points = metric.history.map(p => ({ at: Date.parse(p.t), used: p.v, cycle: 0 }));
    const format = (value: number) => new Intl.NumberFormat(intlLocale(), Math.abs(value) < 0.005 && value !== 0
      ? { maximumSignificantDigits: 2 } : { maximumFractionDigits: 2 }).format(value) + (metric.unit ? " " + metric.unit : "");
    if (points.length < 2 || (compact && ++lines > 2)) {
      return <div className="extension-metric" key={metric.id} style={{ display: "flex", padding: compact ? 0 : "12px 16px", gap: 8, justifyContent: "space-between" }}>
        <span className="ellipsis">{metric.label}</span><strong>{format(metric.value)}</strong>
      </div>;
    }
    const start = points[0].at, end = points[points.length - 1].at;
    const low = Math.min(...points.map(p => p.used)), high = Math.max(...points.map(p => p.used));
    return <HistoryChart key={metric.id} {...{ points, start, end, compact }} drawable title={metric.label} label={metric.label}
      y={p => low === high ? 50 : (high - p.used) / (high - low) * 100}
      readout={p => format(p?.used ?? metric.value)} />;
  })}</>;
}

function HistoryChart({ title, label, points, start, end, compact, drawable, readout, y }: {
  title: string; label: string; points: Point[]; start: number; end: number; compact: boolean; drawable: boolean;
  readout: (point?: Point) => string; y: (point: Point) => number;
}) {
  const [index, setIndex] = useState<number | null>(null);
  const selected = index == null ? undefined : points[index];
  const format = new Intl.DateTimeFormat(intlLocale(), { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  const x = (p: Point) => (p.at - start) / Math.max(end - start, 1) * 300;
  const lines = points.map((p, i) => `${!i || points[i - 1].cycle !== p.cycle ? "M" : "L"}${x(p).toFixed(2)},${y(p).toFixed(2)}`).join("");
  const value = readout(selected);
  return (
    <div style={{ padding: compact ? 0 : "12px 16px 14px", fontSize: compact ? 11 : 12, fontVariantNumeric: "tabular-nums" }}>
      <div style={{ display: "flex", gap: 8, justifyContent: "space-between" }}>
        <span className="ellipsis" style={{ opacity: 0.75 }}>{selected ? format.format(selected.at) : title}</span>
        <strong style={{ whiteSpace: "nowrap" }}>{value}</strong>
      </div>
      {!drawable ? <p className="note" style={{ margin: "18px 0 8px", textAlign: "center" }}>{t("At least two readings are needed to draw a curve.")}</p> : (
        <>
          <svg role="img" aria-label={label + " · " + value}
            tabIndex={compact ? undefined : 0} viewBox="0 0 300 100" preserveAspectRatio="none"
            style={{ display: "block", width: "100%", height: compact ? 46 : 124, overflow: "visible", margin: "10px 0 6px", cursor: compact ? "default" : "crosshair" }}
            onPointerMove={compact ? undefined : e => {
              const box = e.currentTarget.getBoundingClientRect();
              const at = start + (e.clientX - box.left) / box.width * (end - start);
              let nearest = 0;
              for (let i = 1; i < points.length; i++) if (Math.abs(points[i].at - at) < Math.abs(points[nearest].at - at)) nearest = i;
              setIndex(nearest);
            }}
            onPointerLeave={() => setIndex(null)} onBlur={() => setIndex(null)}
            onKeyDown={e => {
              if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
              e.preventDefault();
              const next = (index ?? points.length - 1) + (e.key === "ArrowLeft" ? -1 : 1);
              setIndex(Math.max(0, Math.min(points.length - 1, next)));
            }}>
            {[0, 25, 50, 75, 100].map(step =>
              <line key={step} x1="0" x2="300" y1={step} y2={step} stroke="currentColor" strokeOpacity="0.12" vectorEffect="non-scaling-stroke" />)}
            <path d={lines} stroke={compact ? "currentColor" : "var(--s-accent)"} fill="none" strokeWidth="1.8" strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
            {points.map((p, i) => (points[i - 1]?.cycle !== p.cycle && points[i + 1]?.cycle !== p.cycle) &&
              <path key={p.at} d={`M${x(p)},${y(p)}h0`} stroke="currentColor" strokeWidth="4" strokeLinecap="round" vectorEffect="non-scaling-stroke" />)}
            {selected && <>
              <line x1={x(selected)} x2={x(selected)} y1="0" y2="100" stroke="currentColor" strokeOpacity="0.45" vectorEffect="non-scaling-stroke" />
              <path d={`M${x(selected)},${y(selected)}h0`} stroke="var(--s-accent)" strokeWidth="7" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
            </>}
          </svg>
          {!compact && <div style={{ display: "flex", justifyContent: "space-between", color: "var(--s-text-2)" }}>
            <span>{format.format(start)}</span><span>{format.format(end)}</span>
          </div>}
        </>
      )}
    </div>
  );
}
