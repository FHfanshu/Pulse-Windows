// Ported from upstream Panel/CardLedgers.swift: the detailed card's history for a provider, read when a card
// that shows one opens. Kept for the session and read again once `lifetime` has passed, so sweeping the rail
// does not rescan a store at every ring.
//
// Lives outside React on purpose. A read started from a component's effect is cancelled by the next ring's
// card and would come back as "no history"; here the request always runs to the end and lands in the store.
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState, useSyncExternalStore } from "react";
import type { CardParts } from "../shared/settings";
import { cardSpend, estimatedValue, promptCache, type CardSpend, type PromptCacheReading, type WindowEstimate } from "../shared/spend";

/** Providers whose own transcripts are read (`spend::supports`): Claude Code's and Codex's. The dashboard tab shows only these. */
export const spendProviders: ReadonlySet<string> = new Set(["claudeCode", "codex"]);

/**
 * Providers whose detailed card has spend to show (`spend::supports_card`): those two, and every provider an agent
 * borrows the name of (OpenCode on OpenCode Go, Kimi CLI on Kimi Code, Grok Build on Grok). Asked of Rust once, so a new
 * source needs nothing here; until it answers, the transcript two.
 */
let cardProviders: ReadonlySet<string> = spendProviders;
const cardProviderListeners = new Set<() => void>();
invoke<string[]>("spend_card_providers")
  .then((providers) => {
    cardProviders = new Set(providers);
    cardProviderListeners.forEach((l) => l());
  })
  .catch(() => {});

export function useCardSpendProviders(): ReadonlySet<string> {
  return useSyncExternalStore(
    (listener) => {
      cardProviderListeners.add(listener);
      return () => void cardProviderListeners.delete(listener);
    },
    () => cardProviders,
  );
}

/** Long enough that moving between rings does not rescan, short enough that "Today" is today's. */
export const LIFETIME_MS = 5 * 60 * 1000;

export const needsCardSpend = (parts: CardParts) => !!(parts.figures || parts.chart || parts.topModel || parts.cacheHitRate);

export interface CardLedger {
  /** The last figures, kept while a new read runs so the section does not blank out and come back. */
  spend: CardSpend | null;
  reading: boolean;
  /** Asked and not answered. */
  failed: boolean;
  readAt: number | null;
  readDay: string | null;
  /** When each live session's prompt cache lapses, read on every opening. */
  promptCache: PromptCacheReading | null;
}

const EMPTY: CardLedger = { spend: null, reading: false, failed: false, readAt: null, readDay: null, promptCache: null };
let entries = new Map<string, CardLedger>();
const pending = new Map<string, { day: string }>();
/** Bumped by a reset, so an answer to a question asked before it is dropped. */
let generation = 0;
const listeners = new Set<() => void>();

function patch(provider: string, change: Partial<CardLedger>) {
  entries = new Map(entries).set(provider, { ...(entries.get(provider) ?? EMPTY), ...change });
  listeners.forEach((l) => l());
}

/** A cached reading is fresh only for the local calendar day it describes. */
function readCardSpend(provider: string) {
  const now = new Date();
  const day = now.toDateString();
  const entry = entries.get(provider) ?? EMPTY;
  if (pending.get(provider)?.day === day) return;
  const age = entry.readAt === null ? Infinity : now.getTime() - entry.readAt;
  if (entry.readDay === day && age >= 0 && age < LIFETIME_MS) return;
  const request = { day };
  pending.set(provider, request);
  // The preceding day's amounts would be labelled Today while the new request is running.
  patch(provider, { reading: true, readDay: day, ...(entry.readDay !== day && { spend: null, readAt: null, failed: false }) });
  const finish = (change: Partial<CardLedger>) => {
    if (pending.get(provider) !== request) return;
    pending.delete(provider);
    patch(provider, { ...change, reading: false, readAt: Date.now() });
  };
  cardSpend(provider)
    .then((spend) => finish({ spend, failed: false }))
    .catch(() => finish({ failed: true }));
}

/** Read on open and when the local date changes while this card is selected. */
export function watchCardSpend(provider: string): () => void {
  let day: string | null = null;
  let timer: ReturnType<typeof setTimeout>;
  const check = () => {
    clearTimeout(timer);
    const now = new Date();
    const currentDay = now.toDateString();
    if (currentDay !== day) {
      day = currentDay;
      readCardSpend(provider);
    }
    const midnight = new Date(now);
    midnight.setHours(24, 0, 0, 0);
    // Recheck the wall clock periodically too, in case a clock change moved the next midnight.
    timer = setTimeout(check, Math.min(midnight.getTime() - now.getTime(), 30_000));
  };
  check();
  window.addEventListener("focus", check);
  document.addEventListener("visibilitychange", check);
  return () => {
    clearTimeout(timer);
    window.removeEventListener("focus", check);
    document.removeEventListener("visibilitychange", check);
  };
}

/** The latest session's cache: a directory listing and the tail of one file, cheap enough for every opening. */
export function readPromptCache(provider: string) {
  const asked = generation;
  promptCache(provider)
    .then((reading) => { if (asked === generation) patch(provider, { promptCache: reading }); })
    .catch(() => {});
}

/**
 * What each limit of an account is worth, for the detailed card's "Estimated value" line. Worked from the
 * reading's percentages and the moment they were read, so it is asked once per reading and kept: sweeping the
 * rail past a ring again does not scan its records again.
 */
const valueAnswers = new Map<string, WindowEstimate[]>();
const valueAsked = new Set<string>();
const valueListeners = new Set<() => void>();

export function useEstimatedValues(account: string, reading: string, enabled: boolean): WindowEstimate[] {
  const key = `${account}|${reading}`;
  const [, bump] = useState(0);
  useEffect(() => {
    const listener = () => bump((n) => n + 1);
    valueListeners.add(listener);
    return () => void valueListeners.delete(listener);
  }, []);
  useEffect(() => {
    if (!enabled || valueAnswers.has(key) || valueAsked.has(key)) return;
    valueAsked.add(key);
    const asked = generation;
    estimatedValue(account, true)
      .then((values) => {
        if (asked !== generation) return;
        valueAnswers.set(key, values);
        valueListeners.forEach((l) => l());
      })
      .catch(() => valueAsked.delete(key));
  }, [account, key, enabled]);
  return enabled ? valueAnswers.get(key) ?? [] : [];
}

/** Forget everything, for when Token spend is switched: the old answers were for the other setting. */
export function resetCardLedgers() {
  entries = new Map();
  pending.clear();
  valueAnswers.clear();
  valueAsked.clear();
  generation += 1;
  listeners.forEach((l) => l());
}

const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

export function useCardLedger(provider: string): CardLedger {
  return useSyncExternalStore(subscribe, () => entries.get(provider) ?? EMPTY);
}
