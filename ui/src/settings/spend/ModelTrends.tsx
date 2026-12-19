// Ported from upstream Settings/ModelTrendCharts.swift.
import { useEffect, useState, type KeyboardEvent, type PointerEvent } from "react";
import { t } from "../../shared/i18n";
import { chartDate, dateTime, intlLocale, shortDate, tokensText, type ModelSpendSummary } from "../../shared/spend";
import { Group } from "../Group";
import { FloatingCard, useWidth } from "./SpendCharts";
import "./ModelTrends.css";

type Trend = ModelSpendSummary["trend"];
type Metric = Exclude<keyof Trend[number], "start">;
type Position = { x: number; y: number };
const HEIGHT = 90;
const speed = (value: number) => t("%@ tok/s", new Intl.NumberFormat(intlLocale(), { maximumFractionDigits: 0 }).format(value));
const seconds = (value: number) => t("%@ s", new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 1, maximumFractionDigits: 1 }).format(value));
const percent = (value: number, digits = 1) =>
  new Intl.NumberFormat(intlLocale(), { style: "percent", maximumFractionDigits: digits }).format(value);

export function ModelTrends({ model }: { model: ModelSpendSummary }) {
  const average = (value: number | null, format: (value: number) => string) =>
    value === null ? null : t("Average %@", format(value));
  const shared = { trend: model.trend, hourly: model.trendIsHourly };
  return (
    <Group title={t("Trends")}>
      <div className="model-trends">
        <TrendCard {...shared} metric="tokensPerSecond" label={t("Tokens/s")} figure={average(model.averageSpeed, speed)} format={speed} tint="#d8771c" />
        <TrendCard {...shared} metric="firstToken" label={t("First token")} figure={average(model.averageFirstToken, seconds)} format={seconds} tint="#a762d7" />
        <TrendCard {...shared} metric="cacheHitRate" label={t("Cache hit rate")} figure={average(model.cacheHitRate, (value) => percent(value, 0))} format={percent} tint="#168f8a" />
        <TrendCard {...shared} metric="tokens" label={t("Usage")} figure={tokensText(model.tokens)} format={tokensText} tint="var(--s-accent)" />
      </div>
    </Group>
  );
}

function TrendCard({ trend, hourly, metric, label, figure, format, tint }: {
  trend: Trend;
  hourly: boolean;
  metric: Metric;
  label: string;
  figure: string | null;
  format: (value: number) => string;
  tint: string;
}) {
  const samples = trend.flatMap((point, index) => {
    const value = point[metric];
    return value === null ? [] : [{ index, value, start: point.start }];
  });
  const first = trend[0];
  const last = trend[trend.length - 1];
  const axis = hourly
    ? (start: string) => new Intl.DateTimeFormat(intlLocale(), { hour: "numeric", minute: "2-digit" }).format(new Date(start))
    : shortDate;
  return (
    <div className="model-trend">
      <div className="row-title">{label}</div>
      <div className="model-trend-figure small secondary num">{figure}</div>
      {samples.length ? (
        <TrendPlot samples={samples} slots={trend.length} hourly={hourly} fromZero={metric === "tokens"} label={label} format={format} tint={tint} />
      ) : (
        <div className="model-trend-empty small secondary" style={{ height: HEIGHT }}>{t("Not enough data in this span.")}</div>
      )}
      <div className="model-trend-axis secondary">
        <span>{first && axis(first.start)}</span>
        <span>{last && first !== last && axis(last.start)}</span>
      </div>
    </div>
  );
}

function TrendPlot({ samples, slots, hourly, fromZero, label, format, tint }: {
  samples: { index: number; value: number; start: string }[];
  slots: number;
  hourly: boolean;
  fromZero: boolean;
  label: string;
  format: (value: number) => string;
  tint: string;
}) {
  const [ref, width] = useWidth<HTMLDivElement>();
  const [cursor, setCursor] = useState<number | null>(null);
  useEffect(() => setCursor(null), [samples]);
  let low = samples[0].value;
  let high = low;
  for (const { value } of samples) {
    low = Math.min(low, value);
    high = Math.max(high, value);
  }
  const pad = high > low ? (high - low) * 0.1 : Math.max(Math.abs(high) * 0.1, 0.01);
  const min = fromZero ? 0 : low - pad;
  const max = fromZero ? Math.max(high * 1.1, 1) : high + pad;
  const points = samples.map(({ index, value }) => ({
    x: slots > 1 && width > 6 ? 3 + (width - 6) * index / (slots - 1) : width / 2,
    y: 3 + (HEIGHT - 6) * (1 - (value - min) / (max - min)),
  }));
  const current = Math.min(cursor ?? 0, samples.length - 1);
  const point = points[current];
  const reading = samples[current];
  const date = (hourly ? dateTime : chartDate)(reading.start);
  const value = format(reading.value);

  function move(event: PointerEvent<HTMLDivElement>) {
    const x = event.clientX - event.currentTarget.getBoundingClientRect().left;
    let nearest = 0;
    for (let i = 1; i < points.length; i++) {
      if (Math.abs(points[i].x - x) < Math.abs(points[nearest].x - x)) nearest = i;
    }
    setCursor(nearest);
  }

  function navigate(event: KeyboardEvent<HTMLDivElement>) {
    let next: number;
    switch (event.key) {
      case "ArrowLeft":
      case "ArrowDown": next = current - 1; break;
      case "ArrowRight":
      case "ArrowUp": next = current + 1; break;
      case "Home": next = 0; break;
      case "End": next = samples.length - 1; break;
      default: return;
    }
    event.preventDefault();
    setCursor(Math.max(0, Math.min(next, samples.length - 1)));
  }

  return (
    <div
      ref={ref}
      className="plot model-trend-plot"
      style={{ height: HEIGHT }}
      role="slider"
      tabIndex={0}
      aria-label={label}
      aria-valuemin={1}
      aria-valuemax={samples.length}
      aria-valuenow={current + 1}
      aria-valuetext={`${date} · ${value}`}
      onPointerMove={move}
      onPointerLeave={(event) => { if (event.currentTarget !== document.activeElement) setCursor(null); }}
      onFocus={() => setCursor((old) => old ?? 0)}
      onBlur={() => setCursor(null)}
      onKeyDown={navigate}
    >
      {width > 0 && (
        <svg width={width} height={HEIGHT} aria-hidden="true">
          <path d={smooth(points)} fill="none" stroke={tint} strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />
          {points.length < 40 && points.map(({ x, y }, i) => <circle key={samples[i].index} cx={x} cy={y} r={2.5} fill={tint} />)}
        </svg>
      )}
      {cursor !== null && width > 0 && (
        <>
          <div className="plot-guide" style={{ left: point.x - 0.5 }} />
          <div className="plot-dot" style={{ left: point.x - 2, top: point.y - 2, background: tint }} />
          <FloatingCard left={point.x} right={point.x} bounds={{ w: width, h: HEIGHT }} gap={10}>
            <div className="tip-title">{date}</div>
            <div className="tip-value">{value}</div>
          </FloatingCard>
        </>
      )}
    </div>
  );
}

/** Monotone cubic through the measured points without overshooting them. */
function smooth(points: Position[]): string {
  const path = `M${points[0].x},${points[0].y}`;
  if (points.length <= 2) return path + points.slice(1).map(({ x, y }) => `L${x},${y}`).join("");
  const slopes = points.slice(1).map((end, i) => (end.y - points[i].y) / (end.x - points[i].x || 1));
  const tangents = points.map((_, i) => {
    if (i === 0) return slopes[0];
    if (i === slopes.length) return slopes[i - 1];
    return slopes[i - 1] * slopes[i] <= 0 ? 0 : (slopes[i - 1] + slopes[i]) / 2;
  });
  slopes.forEach((slope, i) => {
    if (slope === 0) {
      tangents[i] = tangents[i + 1] = 0;
      return;
    }
    const length = Math.hypot(tangents[i] / slope, tangents[i + 1] / slope);
    if (length > 3) {
      tangents[i] *= 3 / length;
      tangents[i + 1] *= 3 / length;
    }
  });
  return path + points.slice(1).map((end, i) => {
    const start = points[i];
    const third = (end.x - start.x) / 3;
    return `C${start.x + third},${start.y + tangents[i] * third} ${end.x - third},${end.y - tangents[i + 1] * third} ${end.x},${end.y}`;
  }).join("");
}
