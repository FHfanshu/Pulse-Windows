// Ported from upstream Settings/ServiceStatusGroup.swift: how the provider says its service is doing,
// drawn the way its status page draws it: per component, the state now, history bars, and the page's uptime.
//
// **The provider's word, and said to be.** Pulse does not test the service; the footnote names who reports
// it, the uptime is the page's own figure, and each page keeps its own colours. Read when the pane opens and
// every five minutes while it stays open, never once it is closed. A page that can't be read says so,
// rather than leaving rows to read as healthy.
import { useEffect, useState } from "react";
import { t } from "../../shared/i18n";
import { intlLocale } from "../../shared/spend";
import { Button } from "../controls";
import { Group, Row } from "../Group";
import { useWidth } from "../spend/SpendCharts";
import { describeServiceStatus, openStatusPage, serviceStatus, type StatusComponent, type StatusDay, type StatusFailure, type StatusState, type StatusView } from "./api";
import type { AccountComponentProps } from "./AccountHistoryGroup";
import "./account.css";

/** `status::CHECK_INTERVAL`: status pages are written by people, minutes into an incident. */
const CHECK_MS = 5 * 60 * 1000;

export function ServiceStatusGroup({ id, provider, settings }: AccountComponentProps) {
  // The service, not the account, so every account of it shows this; a switched-off one fetches nothing.
  return settings.enabledAccounts.includes(id) ? <ProviderStatus key={provider} provider={provider} /> : null;
}

function ProviderStatus({ provider }: { provider: string }) {
  const [view, setView] = useState<StatusView | null>(null);
  const [reading, setReading] = useState(true);
  const [expanded, setExpanded] = useState(false);
  const [refreshes, setRefreshes] = useState(0);
  const [visible, setVisible] = useState(() => !document.hidden);

  useEffect(() => {
    const update = () => setVisible(!document.hidden);
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, []);

  // Read on opening and again every five minutes while open; leaving the pane cancels it. A later read that
  // fails replaces the rows with "couldn't read" rather than leaving old ones to pass for current.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = async (force: boolean) => {
      setReading(true);
      try {
        const next = await serviceStatus(provider, force);
        if (!cancelled) setView(next);
      } catch {
        if (!cancelled) setView((old) => old && { ...old, status: null, currentState: null, failure: { kind: "network" } });
      }
      if (cancelled) return;
      setReading(false);
      timer = setTimeout(() => void read(true), CHECK_MS);
    };
    if (refreshes > 0) {
      void read(true);
    } else {
      void describeServiceStatus(provider).then((metadata) => {
        if (cancelled || !metadata) return;
        setView((old) => old ?? metadata);
        void read(false);
      }).catch(() => {});
    }
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [provider, refreshes, visible]);

  if (!view) return null;
  const { status, currentState, failure } = view;
  return (
    <section>
      <Group title={t("Service status")}>
        {status ? (
          <>
            <button className="drill" type="button" aria-expanded={expanded} onClick={() => setExpanded((open) => !open)}>
              <Row title={t("Current status")}>
                {currentState && <span className="status-state" style={{ color: stateColour(view, currentState) }}>{stateTitle(currentState)}</span>}
                <svg className="chevron" width="8" height="12" viewBox="0 0 8 12" aria-hidden style={{ transform: expanded ? "rotate(90deg)" : undefined }}>
                  <path d="M1.5 1.5 6 6l-4.5 4.5" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
                </svg>
              </Row>
            </button>
            {expanded && status.components.map((component) => <ComponentRow key={component.id} component={component} view={view} />)}
          </>
        ) : reading ? (
          <Row title={t("Checking…")}>
            <span className="spinner" role="progressbar" aria-label={t("Checking…")} />
          </Row>
        ) : (
          <Row title={t("Couldn't read the status page.")} subtitle={failure && failureTitle(failure)} />
        )}
        {(expanded || (!status && failure)) && (
          <Row title={t("Status page")} subtitle={view.host}>
            <Button disabled={reading} onClick={() => setRefreshes((count) => count + 1)}>
              {reading ? t("Checking…") : t("Refresh")}
            </Button>
            <Button onClick={() => void openStatusPage(provider)}>{t("Open")}</Button>
          </Row>
        )}
      </Group>
      {(expanded || (!status && failure)) && (
        <p className="status-note">
          {t("As %@ reports it on its status page, read when this page opens and every five minutes while it stays open.", view.company)}
        </p>
      )}
    </section>
  );
}

function failureTitle(failure: StatusFailure): string {
  switch (failure.kind) {
    case "http": return t("The page answered HTTP %@.", failure.code);
    case "timeout": return t("The status request timed out.");
    case "network": return t("Couldn't connect to the status page.");
    case "empty": return t("The page answered, but not with anything Pulse reads for this provider.");
  }
}

/** One component: its name and state, its days, and the uptime line. */
function ComponentRow({ component, view }: { component: StatusComponent; view: StatusView }) {
  const days = component.slots ? component.days.length * component.slots.hours / 24 : component.days.length;
  return (
    <div className="status-component">
      <div className="status-line">
        <span className="status-name">{component.name}</span>
        <span className="status-state" style={{ color: stateColour(view, component.state) }}>{stateTitle(component.state)}</span>
      </div>
      {component.days.length > 0 && (
        <>
          <DayBars component={component} view={view} />
          <div className="status-ends">
            <span>{days >= 90 ? t("90 days ago") : t("%@ days ago", days)}</span>
            <span className="rule" />
            {component.uptime !== null && (
              <>
                <span>{t("%@ uptime", uptimeText(component.uptime))}</span>
                <span className="rule" />
              </>
            )}
            <span>{component.slots ? t("Now") : t("Today")}</span>
          </div>
        </>
      )}
    </div>
  );
}

/** The page's figure as it gives it: up to two decimals, none for 100. */
function uptimeText(value: number): string {
  return new Intl.NumberFormat(intlLocale(), { style: "percent", minimumFractionDigits: 0, maximumFractionDigits: 2 }).format(value / 100);
}

/** What the pane and a notification call it (upstream `ServiceStatus.State.title`). */
export function stateTitle(state: StatusState): string {
  switch (state) {
    case "operational": return t("Operational");
    case "degraded": return t("Degraded performance");
    case "partialOutage": return t("Partial outage");
    case "fullOutage": return t("Full outage");
    case "maintenance": return t("Under maintenance");
    case "unrecognised": return t("Unrecognised status");
  }
}

// MARK: - Bars

/**
 * A bar a day, oldest on the left, at the page's own proportions: bars three units wide with two between,
 * stretched across the row. Each bar's tooltip is its date and the day's worst state.
 */
function DayBars({ component, view }: { component: StatusComponent; view: StatusView }) {
  const [ref, width] = useWidth<HTMLDivElement>();
  const { days, slots } = component;
  const height = 24;
  const bar = slots ? 7 : 3;
  const unit = width / Math.max(days.length * (bar + 2) - 2, 1);
  const radius = view.feed === "statuspage" ? 0 : 1.5;
  const locale = intlLocale();
  const date = new Intl.DateTimeFormat(locale, { year: "numeric", month: "short", day: "numeric" });
  const interval = slots && new Intl.DateTimeFormat(locale, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  const tooltip = (day: StatusDay, index: number) => {
    const state = day.state ? stateTitle(day.state) : t("No data");
    if (slots && interval) {
      const length = slots.hours * 3_600_000;
      const start = Date.parse(slots.start) + index * length;
      return `${interval.formatRange(new Date(start), new Date(start + length))} · ${state}`;
    }
    const [y, m, d] = day.date.split("-").map(Number);
    return y && m && d ? `${date.format(new Date(y, m - 1, d))} · ${state}` : state;
  };
  return (
    <div ref={ref} aria-hidden>
      {width > 0 && (
        <svg className="status-bars" width={width} height={height} viewBox={`0 0 ${width} ${height}`}>
          {days.map((day, index) => (
            <rect key={index} x={index * (bar + 2) * unit} y={0} width={unit * bar} height={height} rx={radius} fill={dayColour(view, day)}>
              <title>{tooltip(day, index)}</title>
            </rect>
          ))}
        </svg>
      )}
    </div>
  );
}

// MARK: - Palette

/**
 * Each page's own colours, taken off the page (2026-10-04): incident.io's for OpenAI, Claude's Statuspage
 * theme for Claude, Flashcat's for DeepSeek.
 */
const palettes = {
  openAi: { operational: 0x24c19a, degraded: 0xfbbf24, partialOutage: 0xf5785c, fullOutage: 0xf87171, maintenance: 0x60a5fa },
  claude: { operational: 0x76ad2a, degraded: 0xfaa72a, partialOutage: 0xe86235, fullOutage: 0xe04343, maintenance: 0x2c84db },
  cursor: { operational: 0x1e8542, degraded: 0xf1c40f, partialOutage: 0xb35e14, fullOutage: 0xde2f1b, maintenance: 0x207ab6 },
  statuspage: { operational: 0x2fcc66, degraded: 0xf1c40f, partialOutage: 0xe67e22, fullOutage: 0xe74c3c, maintenance: 0x3498db },
  standard: { operational: 0x22c55e, degraded: 0xeab308, partialOutage: 0xf97316, fullOutage: 0xef4444, maintenance: 0x3b82f6 },
  openCode: { operational: 0x3f7a55, degraded: 0xf2cf76, partialOutage: 0xf17471, fullOutage: 0xf17471, maintenance: 0x3b82f6 },
};

const hex = (rgb: number) => `#${rgb.toString(16).padStart(6, "0")}`;

function stateColour(view: StatusView, state: StatusState): string {
  if (state === "unrecognised") return "var(--s-text-2)";
  if (view.page === "claude" || view.page === "cursor") return hex(palettes[view.page][state]);
  if (view.feed === "incidentIo") return hex(palettes.openAi[state]);
  if (view.feed === "statuspage" || view.feed === "openCode") return hex(palettes[view.feed][state]);
  return hex(palettes.standard[state]);
}

/** The page's own colour when it gave one; otherwise the state's. A day with no record is drawn faint in both light and dark. */
function dayColour(view: StatusView, day: StatusDay): string {
  if (day.rgb !== null) return hex(day.rgb);
  if (day.state === null) return `color-mix(in srgb, var(--s-text-2) ${view.feed === "openCode" ? 10 : 20}%, transparent)`;
  return stateColour(view, day.state);
}
