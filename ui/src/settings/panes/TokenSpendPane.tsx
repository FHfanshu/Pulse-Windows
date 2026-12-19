// Ported from upstream Settings/TokenSpendPane.swift and SpendPaneModel.swift: the pane whose subject is
// every agent's spending added up. The switch turns reading on; nothing is read while it is off.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef, useState } from "react";
import { t } from "../../shared/i18n";
import { agentName, registerAgents, spendOverview, spendRelease, type SpendAgent, type SpendOverview, type SpendProgress } from "../../shared/spend";
import { updateSettings, type AppSettings } from "../../shared/settings";
import { Button } from "../controls";
import { Group, Row } from "../Group";
import { TokenSpendView, spendSpans, type CustomDays, type SpendSpan } from "../spend/SpendView";
import type { ActivityView } from "../spend/TokenActivity";
import { ToggleRow } from "./ToggleRow";

/** A choice the reader's own pick keeps for the next visit and launch; a stored value no longer offered falls back. */
function usePersisted<T extends string>(key: string, fallback: T, allowed: readonly T[]): [T, (v: T) => void] {
  const [value, setValue] = useState<T>(() => {
    try {
      const stored = localStorage.getItem(key) as T | null;
      return stored && allowed.includes(stored) ? stored : fallback;
    } catch {
      return fallback;
    }
  });
  const set = (next: T) => {
    setValue(next);
    try { localStorage.setItem(key, next); } catch { /* storage can be unavailable */ }
  };
  return [value, set];
}

const activityViews = ["daily", "weekly", "cumulative"] as const;
const customDaysKey = "settings.spendCustomDays";

function localDay(offset = 0): string {
  const date = new Date();
  date.setDate(date.getDate() + offset);
  return [date.getFullYear(), date.getMonth() + 1, date.getDate()].map((part, i) => String(part).padStart(i === 0 ? 4 : 2, "0")).join("-");
}

function validCustomDays(value: unknown, today: string): value is CustomDays {
  const isDay = (day: unknown): day is string => {
    if (typeof day !== "string" || !/^\d{4}-\d{2}-\d{2}$/.test(day) || day < "0001-01-01" || day > today) return false;
    const date = new Date(`${day}T00:00:00Z`);
    return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === day;
  };
  return Array.isArray(value) && value.length === 2 && isDay(value[0]) && isDay(value[1]) && value[0] <= value[1];
}

export function TokenSpendPane({ settings }: { settings: AppSettings }) {
  const enabled = settings.readsTokenSpend;
  const [span, setSpan] = usePersisted<SpendSpan>("settings.spendSpan", "week", spendSpans);
  const [storedDays, setStoredDays] = useState<unknown>(() => {
    try { return JSON.parse(localStorage.getItem(customDaysKey) ?? "null"); } catch { return null; }
  });
  const today = localDay();
  const customDays: CustomDays = validCustomDays(storedDays, today) ? storedDays : [localDay(-6), today];
  const pickCustomDays = (days: CustomDays) => {
    if (!validCustomDays(days, today)) return;
    setStoredDays(days);
    try { localStorage.setItem(customDaysKey, JSON.stringify(days)); } catch { /* storage can be unavailable */ }
  };
  const [activityView, setActivityView] = usePersisted<ActivityView>("settings.spendActivityView", "daily", activityViews);
  // Where the pane has drilled into. Not a setting: it is a way of reading the page in front of you.
  const [agent, setAgent] = useState<SpendAgent | null>(null);
  const [model, setModel] = useState<string | null>(null);
  const [rescan, setRescan] = useState(0);
  // Let a forced read finish before a newer period or drill-down uses its snapshot.
  const consumedRescan = useRef(0);
  const forcedRead = useRef<Promise<void> | null>(null);
  // The window coming back after it was hidden: its scan was let go, so the figures are read again.
  const [revisit, setRevisit] = useState(0);
  const [shown, setShown] = useState<{ key: string; overview: SpendOverview | null } | null>(null);
  const [loading, setLoading] = useState(false);
  const [progress, setProgress] = useState<SpendProgress | null>(null);

  const [first, last] = span === "custom" ? customDays : [null, null];
  const requestKey = JSON.stringify([span, first, last, agent, model]);

  useEffect(() => {
    if (!enabled) {
      setShown(null);
      setAgent(null);
      setModel(null);
      return;
    }
    let live = true;
    setLoading(true);
    const read = async () => {
      await forcedRead.current;
      if (!live) return null;
      const force = rescan !== consumedRescan.current;
      const period = span === "custom" ? { kind: span, first: first!, last: last! } as const : { kind: span };
      const request = spendOverview(period, agent, model, force);
      if (force) {
        consumedRescan.current = rescan;
        forcedRead.current = request.then(() => {}, () => {});
      }
      return request;
    };
    read()
      .then((overview) => live && setShown({ key: requestKey, overview }))
      .catch(() => live && setShown({ key: requestKey, overview: null }))
      .finally(() => {
        if (!live) return;
        setLoading(false);
        setProgress(null);
      });
    // A newer request supersedes this one: its answer must not replace the current figures.
    return () => { live = false; };
  }, [enabled, span, first, last, agent, model, rescan, revisit, requestKey]);

  // "Reading Claude Code…  1/2" while a scan runs; a quiet reread behind figures already on screen sends none.
  useEffect(() => {
    if (!enabled) return;
    const un = listen<SpendProgress>("spend-progress", (e) => {
      registerAgents([{ id: e.payload.agent, name: e.payload.name, icon: null }]);
      setProgress(e.payload);
    });
    const unChanged = listen("spend-changed", () => setRescan((n) => n + 1));
    return () => { void un.then((off) => off()); void unChanged.then((off) => off()); };
  }, [enabled]);

  // The kept scan is let go when Token spend is switched off and when the window goes (upstream `release`).
  useEffect(() => {
    if (!enabled) {
      void spendRelease();
      return;
    }
    const onVisibility = () => {
      if (document.hidden) void spendRelease();
      else setRevisit((n) => n + 1);
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", spendRelease);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", spendRelease);
    };
  }, [enabled]);

  // A model opened under one agent means nothing under another.
  const pickAgent = (next: SpendAgent | null) => {
    setModel(null);
    setAgent(next);
  };

  return (
    <div className="pane-stack">
      <Group title={t("Token spend")}>
        <ToggleRow
          title="Read local usage records"
          subtitle="When enabled, scans local records and exports."
          checked={enabled}
          onChange={(readsTokenSpend) => updateSettings({ readsTokenSpend })}
        />
        {enabled && loading && progress && (
          <Row title={t("Reading %@…", agentName[progress.agent])}>
            <span className="num">{progress.index + 1}/{progress.total}</span>
          </Row>
        )}
        {enabled && (
          <Row title={t("Usage recaps")} wrap>
            <div className="recap-links">
              {([["day", "Daily Recap"], ["week", "Weekly Recap"], ["month", "Monthly Recap"], ["year", "Yearly Recap"]] as const)
                .map(([period, title]) => <Button key={period} onClick={() => invoke("open_recap", { period })}>{t(title)}</Button>)}
            </div>
          </Row>
        )}
      </Group>
      {enabled && (
        <TokenSpendView
          overview={shown?.overview ?? null}
          pending={shown?.key !== requestKey}
          loading={loading}
          span={span}
          onSpan={setSpan}
          today={today}
          customDays={customDays}
          onCustomDays={pickCustomDays}
          agent={agent}
          onAgent={pickAgent}
          model={model}
          onModel={setModel}
          activityView={activityView}
          onActivityView={setActivityView}
          onRescan={() => setRescan((n) => n + 1)}
        />
      )}
    </div>
  );
}
