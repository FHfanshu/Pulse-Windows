// Mirror of crates/pulse-core/src/settings.rs (serde camelCase) plus the IPC hooks
// both windows use.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import type { ProviderUsage } from "./model";

export type PanelSize = "small" | "standard" | "large";
export type RailSpacing = "compact" | "standard" | "roomy";
export type AppLanguage = "system" | "en" | "zh-Hans" | "zh-Hant" | "ja" | "ko" | "ru";
export type RefreshInterval = { type: "adaptive" } | { type: "fixed"; minutes: number };

export interface AppSettings {
  hidesTrayIcon: boolean;
  trayAccount: string | null;
  showsUsageInTray: boolean;
  trayStyle: "figure" | "ring" | "split";
  showsMenuDashboard: boolean;
  openSettingsShortcut: { accelerator: string } | null;
  togglePanelShortcut: { accelerator: string } | null;
  language: AppLanguage;
  launchAtLogin: boolean;
  checksUpdatesAutomatically: boolean;
  isPanelVisible: boolean;
  hidesInFullScreen: boolean;
  hidesInCaptures: boolean;
  snapsToEdges: boolean;
  followsActiveDisplay: boolean;
  panelSize: PanelSize;
  railSpacing: RailSpacing;
  topRailShowsPercentages: boolean;
  sideRailShowsPercentages: boolean;
  labelAboveRing: boolean;
  freeAcrossFiguresBeside: boolean;
  usesRoundEnds: boolean;
  usesGlass: boolean;
  glassTransparency: number;
  glassGlitter: boolean;
  usesLightPanel: boolean;
  autoCollapse: boolean;
  detailedCards: string[];
  detailedCardsConfigured: boolean;
  cardParts: Record<string, Partial<Record<CardPart, boolean>>>;
  quotaCurveWindows: Record<string, string>;
  quotaCurveSpans: Record<string, CurveSpan>;
  accountNames: Record<string, string>;
  hiddenGroups: Record<string, string[]>;
  segmentedBars: boolean;
  showsWindowClock: boolean;
  windowClockDirection: "elapsed" | "remaining";
  showsForecast: boolean;
  showsRemaining: boolean;
  /** Keep a spent ring filled while counting down (upstream); off draws the true remainder. */
  keepsExhaustedRingFilled: boolean;
  warningThreshold: number;
  dockShowsAlertColor: boolean;
  showsSecondRing: boolean;
  animatesRingActivity: boolean;
  splitAccounts: string[];
  pinnedWindows: Record<string, string>;
  ringTints: Record<string, string>;
  enabledAccounts: string[];
  extraAccounts: { id: string; provider: string; name: string }[];
  providerOrder: string[];
  offeredProviders: string[];
  sources: Record<string, string>;
  serverAddresses: Record<string, string>;
  balanceBases: Record<string, string>;
  balanceBudgets: Record<string, number>;
  sessionBrowsers: Record<string, string>;
  refreshInterval: RefreshInterval;
  networkProxy: { mode?: "system" | "manual" | "direct" | "requireSystem"; enabled: boolean; scheme: string; host: string; port: number };
  readsTokenSpend: boolean;
  recapMonthlyPrice: number | null;
  recapHidesProjects: boolean;
  recapAnnouncedMonth: string | null;
  /** Window starter (off by default): provider ids, the hours it may act in, and its last attempt per provider. */
  primedProviders: string[];
  primerHours: { start: number; end: number };
  primerRunOutcomes: Record<string, string>;
  /** Seconds since 1970. */
  primerRunTimes: Record<string, number>;
  lowBalanceAlerts: Record<string, number>;
  alertThreshold: number | null;
  alertsOnReset: boolean;
  alertsBeforeWeeklyReset: boolean;
  alertsBeforeCreditExpiry: boolean;
  alertsOnFailure: boolean;
  alertsOnOutage: boolean;
  alertsOnRecap: boolean;
}

export interface ProviderInfo {
  id: string;
  name: string;
  icon: string;
  multipleAccounts: boolean;
}

export interface UsagePayload {
  usages: ProviderUsage[];
  refreshing: string[];
}

export const updateSettings = (patch: Partial<AppSettings>) => invoke<AppSettings>("update_settings", { patch });

export type CurveSpan = "currentWindow" | "day" | "week";
export type CardPart = "plan" | "updated" | "forecast" | "value" | "figures" | "chart" | "topModel" | "cacheHitRate" | "promptCache" | "usageCurve" | "amounts" | "productShare" | "lastStep" | "resetCredits";
export type CardParts = Partial<Record<CardPart, boolean>>;

/** Explicit choices override the Windows defaults and the previous global forecast switch. */
export function cardParts(s: AppSettings, id: string): CardParts {
  if (!s.detailedCards.includes(id)) return { forecast: s.showsForecast };
  return {
    plan: true, updated: true, forecast: s.showsForecast, value: true, figures: true,
    chart: true, topModel: true, cacheHitRate: true, promptCache: true, lastStep: true,
    ...s.cardParts?.[id],
  };
}

/** Live settings: loaded once, then kept current from `settings-changed`.
 *
 *  Windows difference: the first read is retried until it succeeds. A panel that started before the
 *  backend answered used to keep its defaults for good (the standard size, no detailed card) and push
 *  those to Rust as its geometry; it stays `null` instead, which callers treat as "not known yet". */
export function useSettings(): AppSettings | null {
  const [settings, setSettings] = useState<AppSettings | null>(null);
  useEffect(() => {
    let live = true;
    let retry: number | undefined;
    // A newer `settings-changed` payload must not be overwritten by a read that was slower than it.
    let heard = false;
    const load = (attempt: number) => {
      invoke<AppSettings>("get_settings").then(
        (loaded) => {
          if (live && !heard) setSettings(loaded);
        },
        () => {
          if (live) retry = window.setTimeout(() => load(attempt + 1), Math.min(100 * 2 ** attempt, 2000));
        },
      );
    };
    const un = listen<AppSettings>("settings-changed", (e) => {
      heard = true;
      setSettings(e.payload);
    });
    load(0);
    return () => {
      live = false;
      window.clearTimeout(retry);
      void un.then((f) => f());
    };
  }, []);
  return settings;
}

/** Live readings from `usage-changed`. */
export function useUsage(): UsagePayload {
  const [payload, setPayload] = useState<UsagePayload>({ usages: [], refreshing: [] });
  useEffect(() => {
    invoke<UsagePayload>("get_snapshot").then(setPayload);
    const un = listen<UsagePayload>("usage-changed", (e) => setPayload(e.payload));
    return () => void un.then((f) => f());
  }, []);
  return payload;
}

/** The account whose card shows this PC's records for `provider`: the first account, the one the records
 *  belong to, while it is on the panel; otherwise the first of the provider's accounts that is (a Windows
 *  difference: upstream shows them on the first account only, so a panel of added accounts showed none). */
export function recordsAccount(settings: Pick<AppSettings, "enabledAccounts">, provider: string): string | null {
  if (settings.enabledAccounts.includes(provider)) return provider;
  return settings.enabledAccounts.find((id) => id.split("#")[0] === provider) ?? null;
}
