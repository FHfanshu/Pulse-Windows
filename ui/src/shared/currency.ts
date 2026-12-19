import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useSyncExternalStore } from "react";

export const currencies = ["USD", "CNY", "HKD", "TWD", "JPY", "KRW", "RUB"] as const;
export type DisplayCurrency = typeof currencies[number];

export interface CurrencyState {
  currency: DisplayCurrency;
  manualRate: number | null;
  fetchedRate: number | null;
  updatedAt: number | null;
}

type CurrencyChange =
  | { action: "select"; currency: DisplayCurrency }
  | { action: "setRate"; currency: DisplayCurrency; rate: number }
  | { action: "clearRate"; currency: DisplayCurrency };

let current: { state: CurrencyState | null; failed: boolean } = { state: null, failed: false };
const listeners = new Set<() => void>();
let stop: (() => void) | undefined;
let readId = 0;

async function reload() {
  const id = ++readId;
  try {
    const state = await invoke<CurrencyState>("get_display_currency");
    if (id !== readId) return;
    current = { state, failed: false };
  } catch {
    if (id !== readId) return;
    current = { ...current, failed: true };
  }
  listeners.forEach((notify) => notify());
}

async function sync() {
  await reload();
  if (current.state && current.state.currency !== "USD") {
    void invoke("refresh_exchange_rates").catch(() => {});
  }
}

function subscribe(notify: () => void) {
  listeners.add(notify);
  if (!stop) {
    const subscription = listen("display-currency-changed", () => void sync()).catch(() => undefined);
    const timer = window.setInterval(() => void sync(), 20 * 60 * 1000);
    void subscription.then(() => { if (stop) void sync(); });
    stop = () => {
      window.clearInterval(timer);
      void subscription.then((unlisten) => unlisten?.());
    };
  }
  return () => {
    listeners.delete(notify);
    if (listeners.size === 0) {
      stop?.();
      stop = undefined;
    }
  };
}

const getSnapshot = () => current;

/** Call in each webview's React root to redraw estimates when the currency or rates change. */
export function useDisplayCurrency() {
  return useSyncExternalStore(subscribe, getSnapshot);
}

export async function changeDisplayCurrency(change: CurrencyChange) {
  await invoke("set_display_currency", { change });
  await sync();
}

/** Converts a USD API estimate at display time. Callers with a provider amount retain its own currency. */
export function convertUsdEstimate(amount: number, state: CurrencyState | null = current.state): { amount: number; currency: DisplayCurrency } {
  if (state && state.currency !== "USD") {
    for (const rate of [state.manualRate, state.fetchedRate]) {
      if (rate !== null && Number.isFinite(rate) && rate > 0) {
        const converted = amount * rate;
        if (Number.isFinite(converted)) return { amount: converted, currency: state.currency };
      }
    }
  }
  return { amount, currency: "USD" };
}

/** Blank clears the override. Invalid input must leave the persisted rate alone. */
export function parseManualRate(input: string): number | null | undefined {
  const text = input.trim();
  if (!text) return null;
  let rate: number;
  if (/^\d+(?:[.,]\d+)?$/.test(text)) rate = Number(text.replace(",", "."));
  else if (/^\d{1,3}(?:,\d{3})+(?:\.\d+)?$/.test(text)) rate = Number(text.replace(/,/g, ""));
  else return undefined;
  return rate > 0 && rate <= 100_000 ? rate : undefined;
}
