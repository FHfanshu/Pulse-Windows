// Ported from upstream Panel/FloatingUsagePanelContent.swift and UsageDockView.swift.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion, useMotionValue, useMotionValueEvent, useSpring } from "motion/react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { setLanguage } from "../shared/i18n";
import { intlLocale } from "../shared/spend";
import { useDisplayCurrency } from "../shared/currency";
import { useAgentActivity } from "./useAgentActivity";
import { elapsedFraction, headlineWindow, isSpent, percentText, secondWindow } from "../shared/model";
import { cardParts, recordsAccount, useSettings, useUsage } from "../shared/settings";
import { Card } from "./Card";
import { needsCardSpend, readPromptCache, resetCardLedgers, spendProviders, useCardSpendProviders, watchCardSpend } from "./cardLedgers";
import { providerNames } from "./Icon";
import { axisOf, defaultMetrics, detailCardLayout, dockLayout, panelSize, PanelSizeScale, RailSpacingScale, type Edge, type PanelMetrics } from "./layout";
import { Ring } from "./Ring";
import { railSlots } from "./slots";
import { berthPath } from "./shapes";
import { useRailMorph, type Vec } from "./morph";
import { GlassLook, useNativeBackdrop } from "./glass";
import { RailOutline, wakeNativeShapes } from "./nativeShapes";
import { ink, LightPanel, Surface } from "./scheme";
import { pulseColors, spring, usageColor } from "./tint";

interface Rect { x: number; y: number; w: number; h: number }
interface PanelLayout { frame: Rect; rail: Rect; edge: Edge; docked: boolean; morph?: boolean; visible: Rect }
interface PointerEvent { point: [number, number] | null; pressed: boolean; dragging: boolean }

const SLACK = 8;

/** The part of the window (along its length for a rail down a side, else along its width) the screen shows. */
function shownOfWindow(layout: PanelLayout, vertical: boolean): { lo: number; hi: number } {
  const { frame, visible } = layout;
  const start = vertical ? frame.y : frame.x;
  const length = vertical ? frame.h : frame.w;
  const from = vertical ? visible.y : visible.x;
  const to = from + (vertical ? visible.h : visible.w);
  const lo = Math.min(length, Math.max(0, from - start));
  return { lo, hi: Math.max(lo, Math.min(length, to - start)) };
}

const contains = (r: Rect, x: number, y: number) => x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;

export function App() {
  useDisplayCurrency();
  const activity = useAgentActivity();
  const { usages, refreshing: refreshingIds } = useUsage();
  const stored = useSettings();
  const nativeBackdrop = useNativeBackdrop();
  const [layout, setLayout] = useState<PanelLayout | null>(null);
  const pointer = useRef<PointerEvent["point"]>(null);
  const updateHover = useRef<() => void>(() => {});
  const [selected, setSelected] = useState<string | null>(null);
  // Upstream `isHovered` / `hideAfterDelay`: whether the pointer is on the panel, which is what draws a
  // collapsed rail out, and a moment's grace before it goes, so clipping a corner does not make it flinch.
  const [hovered, setHovered] = useState(false);
  const hideTimer = useRef<number | null>(null);
  const draggingRef = useRef(false);
  const cardOpacity = useMotionValue(0);
  const [cardHeight, setCardHeight] = useState<number | null>(null);
  const refreshing = useMemo(() => new Set(refreshingIds), [refreshingIds]);
  const hoveredItem = useRef<string | null>(null);
  // One ring per account, or per model group for a split account (upstream `RailSlot.rail`).
  const slots = useMemo(() => railSlots(usages, stored?.splitAccounts ?? [], stored?.hiddenGroups), [usages, stored?.splitAccounts, stored?.hiddenGroups]);
  const slotsRef = useRef(slots);
  slotsRef.current = slots;

  const settings = {
    showsRemaining: stored?.showsRemaining ?? false,
    keepsExhaustedRingFilled: stored?.keepsExhaustedRingFilled ?? true,
    warningAt: (stored?.warningThreshold ?? 75) / 100,
    usesGlass: stored?.usesGlass ?? false,
    glassTransparency: stored?.glassTransparency ?? 0.5,
    glassGlitter: stored?.glassGlitter ?? true,
    // Light only for the solid surface: glass is always drawn dark (upstream `panelScheme`).
    light: (stored?.usesLightPanel ?? false) && !(stored?.usesGlass ?? false),
    autoCollapse: stored?.autoCollapse ?? false,
    dockShowsAlertColor: stored?.dockShowsAlertColor ?? true,
    showsSecondRing: stored?.showsSecondRing ?? false,
    showsWindowClock: stored?.showsWindowClock ?? false,
    clockRemaining: stored?.windowClockDirection === "remaining",
    animatesActivity: stored?.animatesRingActivity ?? true,
    pinned: stored?.pinnedWindows ?? {},
    tints: stored?.ringTints ?? {},
  };
  if (stored) setLanguage(stored.language);

  useEffect(() => {
    const un = [
      listen<PanelLayout>("panel-layout", (e) => setLayout(e.payload)),
      listen<PointerEvent>("pointer", (e) => {
        pointer.current = e.payload.point;
        draggingRef.current = e.payload.dragging;
        updateHover.current();
      }),
      listen<[number, number]>("rail-click", (e) => clickAt(e.payload[0], e.payload[1])),
    ];
    return () => un.forEach((p) => p.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const metrics: PanelMetrics = useMemo(
    () => ({
      ...defaultMetrics,
      scale: PanelSizeScale[stored?.panelSize ?? "standard"],
      spacing: RailSpacingScale[stored?.railSpacing ?? "standard"],
      topRailShowsPercentages: stored?.topRailShowsPercentages ?? false,
      sideRailShowsPercentages: stored?.sideRailShowsPercentages ?? true,
      labelAboveRing: stored?.labelAboveRing ?? false,
      freeAcrossFiguresBeside: stored?.freeAcrossFiguresBeside ?? false,
      usesRoundEnds: stored?.usesRoundEnds ?? false,
      showsWindowClock: stored?.showsWindowClock ?? false,
      showsForecast: stored?.enabledAccounts.some(id => cardParts(stored, id).forecast) ?? false,
      showsDetailedCard: stored?.enabledAccounts.some((account) => stored.detailedCards.includes(account)) ?? false,
      railCapacity: Math.max(slots.length, 1),
    }),
    [stored, slots.length],
  );
  const D = dockLayout(metrics);
  const C = detailCardLayout(metrics);

  // Hand Rust the sizes for every axis/docking so it can place and drag the window.
  // Windows difference: not before the settings are known. The first geometry is what shows the window,
  // and one computed from default metrics (standard size, no detailed card) sized it for the wrong panel.
  useEffect(() => {
    if (!slots.length || !stored) return;
    const shapes = (edge: Edge, docked: boolean) => {
      const panel = panelSize(metrics, edge, docked);
      const rail = D.size(slots.length, axisOf(edge), docked);
      return { panel: { w: panel.w, h: panel.h }, rail: { w: rail.w, h: rail.h } };
    };
    invoke("set_geometry", {
      geometry: {
        verticalDocked: shapes("right", true),
        verticalFree: shapes("right", false),
        horizontalDocked: shapes("top", true),
        horizontalFree: shapes("top", false),
      },
    });
  }, [metrics, slots.length, stored !== null]); // eslint-disable-line react-hooks/exhaustive-deps

  const edge = layout?.edge ?? "right";
  const axis = axisOf(edge);
  const docked = layout?.docked ?? true;
  const vertical = axis === "vertical";
  const rail = layout?.rail ?? { x: 0, y: 0, w: 0, h: 0 };

  const entries = slots.map(({ id, account, usage: u }) => {
    const pin = settings.pinned[account];
    const scope = id !== account ? u.windows[0]?.scope : null;
    const name = stored?.accountNames?.[account] || stored?.extraAccounts?.find(a => a.id === account)?.name;
    const label = name || providerNames[u.account.provider] || u.account.provider;
    const title = scope ? `${label} · ${scope}` : label;
    const icon = (scope && u.windows[0]?.iconProvider) || (u.account.provider === "extension" ? account : u.account.provider);
    return { id, account, usage: u, icon, title, headline: headlineWindow(u, pin), second: settings.showsSecondRing ? secondWindow(u, pin) : null };
  });
  // Windows difference: the rail is drawn from `shown`, which morphs between shapes (morph.ts); the layout
  // from Rust is where it ends up. Each ring item sits at its centre's offset from the rail's centre.
  const railSize = D.size(entries.length, axis, docked);
  const itemOffsets = entries.map((_, i): Vec => {
    const along = D.endPadding(docked) + i * D.ringStep(axis, docked) + D.itemLength(axis, docked) / 2 - (vertical ? railSize.h : railSize.w) / 2;
    return vertical ? [0, along] : [along, 0];
  });
  const shown = useRailMorph(layout, railSize, itemOffsets, () => void invoke("morph_settled"));
  const morphing = shown?.morphing ?? false;
  // Upstream `isExpanded`: hiding is only for the docked panel (out on the desktop the rail is where the user
  // put it, and a pill in the middle of the screen is neither out of the way nor easy to find again). Derived,
  // so switching auto-hide off takes effect at once rather than at the pointer's next visit.
  const expanded = !settings.autoCollapse || !docked || hovered;
  // The berth growing out of the sliver and back (upstream `.spring(response: 0.32, dampingFraction: 0.86)`
  // on `isExpanded`): 1 is the full rail, 0 the sliver.
  const openness = useSpring(expanded ? 1 : 0, spring(0.32, 0.86));
  const [shownOpenness, setShownOpenness] = useState(expanded ? 1 : 0);
  useMotionValueEvent(openness, "change", setShownOpenness);
  useEffect(() => {
    openness.set(expanded ? 1 : 0);
    wakeNativeShapes();
  }, [expanded, openness]);
  // The card's spring runs outside React; make sure its outline keeps being sent while it opens and closes.
  useEffect(() => wakeNativeShapes(), [selected]);
  const selectedIndex = entries.findIndex((e) => e.id === selected);
  const selectedEntry = selectedIndex >= 0 ? entries[selectedIndex] : null;

  // The detailed card's recent activity: this account's detailed switch is on, it is the account this PC's
  // records are shown on (`recordsAccount`), and Token spend is on (upstream `showsSpend`).
  const readsSpend = stored?.readsTokenSpend ?? false;
  const cardSpendProviders = useCardSpendProviders();
  const selectedProvider = selectedEntry?.usage.account.provider ?? null;
  const selectedAccount = selectedEntry?.account;
  const parts = useMemo(() => selectedAccount && stored ? cardParts(stored, selectedAccount) : {}, [stored, selectedAccount]);
  const recordsProvider = readsSpend && stored && selectedProvider && recordsAccount(stored, selectedProvider) === selectedEntry?.account
    ? selectedProvider : null;
  const ledgerProvider = recordsProvider && needsCardSpend(parts) && cardSpendProviders.has(recordsProvider) ? recordsProvider : null;
  const showsPromptCache = recordsProvider === "claudeCode" && !!parts.promptCache;
  const [spendRevision, setSpendRevision] = useState(0);
  useEffect(() => {
    const reset = () => { resetCardLedgers(); setSpendRevision(n => n + 1); };
    const listeners = [listen("spend-changed", reset), listen("account-forgotten", reset)];
    return () => listeners.forEach(l => { void l.then(stop => stop()); });
  }, []);
  useEffect(() => resetCardLedgers, [readsSpend]);
  useEffect(() => {
    if (ledgerProvider) return watchCardSpend(ledgerProvider);
  }, [ledgerProvider, selected, spendRevision]);
  useEffect(() => {
    if (showsPromptCache) readPromptCache("claudeCode");
  }, [showsPromptCache, selected, spendRevision]);

  const ringCentre = (i: number) => D.firstRingAlong(docked, axis) + i * D.ringStep(axis, docked);
  const ringCentreAcross = D.ringCentreAcross(axis, docked);
  const panelAlong = vertical ? layout?.frame.h ?? 0 : layout?.frame.w ?? 0;
  const railAlong = vertical ? rail.y : rail.x;
  const cardAlong = vertical ? cardHeight ?? C.estimatedHeight : C.width;
  // Windows difference: SwiftUI animates the card and its pointer together. Spring the ring anchor
  // once, then derive placement and the pointer from it and the height actually drawn. Springing
  // placement again on every height frame made the card lag while the pointer jumped ahead.
  const cardAnchor = useSpring(0, spring(0.28, 0.84));
  const [shownAnchor, setShownAnchor] = useState(0);
  useMotionValueEvent(cardAnchor, "change", setShownAnchor);
  const previousSelection = useRef<string | null>(null);
  const targetAnchor = selectedIndex < 0 ? null : ringCentre(selectedIndex);
  useLayoutEffect(() => {
    if (targetAnchor == null) {
      previousSelection.current = null;
      return;
    }
    if (previousSelection.current == null) cardAnchor.jump(targetAnchor);
    else cardAnchor.set(targetAnchor);
    previousSelection.current = selected;
  }, [selected, targetAnchor, cardAnchor]);
  // Windows difference: the window is as big as the biggest card needs, which a small display can be
  // too short for, so it can reach past the screen. The card is kept to what the screen shows of it:
  // slid along the rail only that far, and (below) shortened when even that is not enough.
  const onScreen = layout ? shownOfWindow(layout, vertical) : { lo: 0, hi: panelAlong };
  const cardPadding = (i: number, anchor = ringCentre(i)) => {
    const raw = anchor - cardAlong / 2;
    const first = onScreen.lo - railAlong;
    const last = Math.max(onScreen.hi - railAlong - cardAlong, first);
    return Math.min(Math.max(raw, first), last);
  };
  // How tall the card may be, pointer excluded: along a rail down a side, the room along it; across
  // a rail lying across, from the rail to the screen's edge on the side it opens to (upstream
  // `PanelPlacement.cardRoom`, which has no side case, as AppKit keeps a window on its screen).
  const cardRoom = (): number | null => {
    if (!layout) return null;
    if (vertical) return onScreen.hi - onScreen.lo;
    const across = shownOfWindow(layout, true);
    const room = edge === "top" ? across.hi - (rail.y + rail.h) : rail.y - across.lo;
    return Math.max(room - C.horizontalGap - C.pointerWidth, 0);
  };
  const pointerCentre = (i: number) => {
    const raw = shownAnchor - cardPadding(i, shownAnchor);
    const inset = C.cornerRadius + C.pointerHeight / 2;
    const first = Math.min(inset, cardAlong / 2);
    const last = Math.max(cardAlong - inset, first);
    return Math.min(Math.max(raw, first), last);
  };

  /** Item rects in window coordinates, for hover selection (upstream PointerEntryReporter). */
  const itemRect = (i: number): Rect => {
    const start = D.endPadding(docked) + i * D.ringStep(axis, docked);
    const len = D.itemLength(axis, docked);
    const across = D.thickness(axis, docked);
    return vertical
      ? { x: rail.x, y: rail.y + start, w: across, h: len }
      : { x: rail.x + start, y: rail.y, w: len, h: across };
  };

  const cardBand = (): Rect | null => {
    if (selectedIndex < 0 || !layout) return null;
    const start = railAlong + cardPadding(selectedIndex, shownAnchor) - SLACK;
    const length = cardAlong + SLACK * 2;
    return vertical
      ? { x: 0, y: start, w: layout.frame.w, h: length }
      : { x: start, y: 0, w: length, h: layout.frame.h };
  };

  /** Upstream `PanelHitArea.strip`: the collapsed sliver's target, hard against the screen edge and centred
   *  along the rail's band, with the card band's forgiveness along the run so it is not a trip wire. */
  const strip = (): Rect => {
    const hit = D.collapsedHitSize(axis);
    switch (edge) {
      case "left": return { x: rail.x, y: rail.y + rail.h / 2 - hit.h / 2 - SLACK, w: hit.w, h: hit.h + SLACK * 2 };
      case "right": return { x: rail.x + rail.w - hit.w, y: rail.y + rail.h / 2 - hit.h / 2 - SLACK, w: hit.w, h: hit.h + SLACK * 2 };
      case "top": return { x: rail.x + rail.w / 2 - hit.w / 2 - SLACK, y: rail.y, w: hit.w + SLACK * 2, h: hit.h };
      case "bottom": return { x: rail.x + rail.w / 2 - hit.w / 2 - SLACK, y: rail.y + rail.h - hit.h, w: hit.w + SLACK * 2, h: hit.h };
    }
  };

  // Upstream `scheduleHide`: 320 ms after the pointer leaves, never mid-drag (the pointer is far from the panel
  // by design while it is carried); the end of a drag reports the pointer again, which re-arms it.
  const scheduleHide = () => {
    if (!hovered || hideTimer.current != null) return;
    hideTimer.current = window.setTimeout(() => {
      hideTimer.current = null;
      if (!draggingRef.current) setHovered(false);
    }, 320);
  };
  const cancelHide = () => {
    if (hideTimer.current != null) window.clearTimeout(hideTimer.current);
    hideTimer.current = null;
  };
  useEffect(() => cancelHide, []);

  // Windows difference: hit-test sampler events against the last committed geometry. Moving
  // within one item shouldn't render the panel or defer selection to a second React commit.
  const hitTest = () => {
    const dragging = draggingRef.current;
    // Windows difference: no hover card while the rail is still morphing (the window is oversize for it).
    if (!layout || dragging || morphing) {
      if (dragging || morphing) {
        hoveredItem.current = null;
        setSelected(null);
      }
      return;
    }
    if (!pointer.current) {
      hoveredItem.current = null;
      setSelected(null);
      scheduleHide();
      return;
    }
    const [x, y] = pointer.current;
    const band = cardBand();
    // Collapsed, only the sliver's own target counts: the rail's full extent would hold the panel open across
    // the empty space it is not drawing in.
    const over = expanded ? contains(rail, x, y) || (band ? contains(band, x, y) : false) : contains(strip(), x, y);
    if (!over) {
      hoveredItem.current = null;
      setSelected(null);
      scheduleHide();
      return;
    }
    // The pointer being on the panel is what "hovered" means, however it got there (a floating panel dragged to
    // an edge docks with the pointer already on it). Hiding only happens when this same test says it is off.
    cancelHide();
    if (!hovered) setHovered(true);
    // The rings are invisible while collapsed, and an invisible ring must not open a card.
    if (!expanded) return;
    const hit = entries.findIndex((_, i) => contains(itemRect(i), x, y));
    const id = hit >= 0 ? entries[hit].id : null;
    if (id && id !== hoveredItem.current) setSelected(id);
    hoveredItem.current = id;
  };
  useLayoutEffect(() => { updateHover.current = hitTest; });
  // A stationary pointer can become a hit when the rail moves or opens under it.
  useLayoutEffect(() => { updateHover.current(); }, [layout, morphing, expanded]);

  // Tell Rust where input belongs; everything else stays click-through. Collapsed, that is the sliver's target
  // alone (upstream: how much of the panel can be grabbed depends on whether the rail is drawn out).
  useEffect(() => {
    if (!layout) return;
    if (!expanded) {
      invoke("set_hit_rects", { rects: [strip()], grab: strip() });
      return;
    }
    const band = cardBand();
    invoke("set_hit_rects", { rects: band ? [rail, band] : [rail], grab: rail });
  }, [layout, selected, cardHeight, shownAnchor, expanded]); // eslint-disable-line react-hooks/exhaustive-deps

  const clickAt = useCallback((x: number, y: number) => {
    setLayout((current) => {
      if (!current) return current;
      // Ring hit test: within 1.08 × radius of a ring centre (upstream PanelHitArea.slot).
      {
        const list = slotsRef.current;
        const ax = axisOf(current.edge);
        const radius = (D.ringDiameter / 2) * 1.08;
        const across = D.ringCentreAcross(ax, current.docked);
        list.forEach((u, i) => {
          const along = D.firstRingAlong(current.docked, ax) + i * D.ringStep(ax, current.docked);
          const cx = current.rail.x + (ax === "vertical" ? across : along);
          const cy = current.rail.y + (ax === "vertical" ? along : across);
          if ((x - cx) ** 2 + (y - cy) ** 2 <= radius * radius) {
            invoke("refresh", { account: u.account });
          }
        });
      }
      return current;
    });
  }, [D]);

  const alert = useMemo(() => {
    if (!settings.dockShowsAlertColor) return null;
    let worst: ReturnType<typeof headlineWindow> = null;
    for (const e of entries) if (e.headline && (!worst || e.headline.usedFraction > worst.usedFraction)) worst = e.headline;
    if (!worst || !(worst.isExhausted || worst.usedFraction >= settings.warningAt)) return null;
    return usageColor(worst.usedFraction, isSpent(worst), settings.warningAt, settings.light);
  }, [entries]); // eslint-disable-line react-hooks/exhaustive-deps

  if (!layout || !slots.length || !shown) return null;

  // Upstream `currentSize` inside a frame pinned to the rail's full size: the berth is the sliver collapsed and
  // the rail open, laid against the screen edge and centred along it, so nothing around it moves.
  const sliver = D.collapsedSize(axisOf(shown.edge));
  const open = Math.min(Math.max(shownOpenness, 0), 1);
  const berthW = sliver.w + (shown.w - sliver.w) * open;
  const berthH = sliver.h + (shown.h - sliver.h) * open;
  const berthX = shown.edge === "right" ? shown.w - berthW : shown.edge === "left" ? 0 : (shown.w - berthW) / 2;
  const berthY = shown.edge === "bottom" ? shown.h - berthH : shown.edge === "top" ? 0 : (shown.h - berthH) / 2;
  const berth = berthPath(berthW, berthH, shown.edge, shown.d, shownOpenness, {
    flareHeight: D.flareHeight, flareWidth: D.flareWidth, cornerRadius: D.cornerRadius,
    collapsedWidth: D.collapsedWidth, usesRoundEnds: metrics.usesRoundEnds,
  });

  // Card placement relative to the rail (upstream cardAlignment + cardOffset + padding).
  const reach = C.width + C.pointerWidth + C.horizontalGap;
  const cardStyle = (i: number): { left: number; top: number } => {
    const along = cardPadding(i, shownAnchor);
    switch (edge) {
      case "right": return { left: rail.x - reach, top: rail.y + along };
      case "left": return { left: rail.x + rail.w + C.horizontalGap, top: rail.y + along };
      case "top": return { left: rail.x + along, top: rail.y + rail.h + C.horizontalGap };
      case "bottom": return { left: rail.x + along, top: rail.y - C.horizontalGap - (cardHeight ?? C.estimatedHeight) - C.pointerWidth };
    }
  };
  const direction = edge === "left" || edge === "top" ? 1 : -1;
  const revealOrigin = (index: number) => {
    const gap = cardPadding(index);
    const box = gap + cardAlong;
    const alongRatio = box > 0 ? Math.min(Math.max((gap + cardAlong / 2) / box, 0), 1) : 0.5;
    const acrossRatio = edge === "left" || edge === "top" ? 0 : 1;
    return vertical ? `${acrossRatio * 100}% ${alongRatio * 100}%` : `${alongRatio * 100}% ${acrossRatio * 100}%`;
  };
  const slide = vertical ? { x: 10 * direction } : { y: 10 * direction };

  return (
    <LightPanel.Provider value={settings.light}>
    <GlassLook.Provider value={settings.glassGlitter}>
    <div className={`panel${settings.light ? " light" : ""}`} onContextMenu={(e) => { e.preventDefault(); invoke("open_settings"); }}>
      <div
        className="rail"
        style={{ left: shown.x, top: shown.y, width: shown.w, height: shown.h }}
        onPointerDown={(e) => { if (e.button === 0) invoke("rail_press", { x: e.clientX, y: e.clientY }); }}
      >
        <RailOutline d={berth} x={shown.x + berthX} y={shown.y + berthY} />
        <svg className="berth" width={berthW} height={berthH} style={{ left: berthX, top: berthY }}>
          <Surface
            d={berth}
            width={berthW}
            height={berthH}
            usesGlass={settings.usesGlass}
            glassTransparency={settings.glassTransparency}
            light={settings.light}
            nativeBackdrop={nativeBackdrop}
            screenEdge={shown.d > 0.5 ? shown.edge : null}
            // Only the sliver carries the alert colour: open, the rings already say which limit is where.
            tint={expanded ? null : alert}
          />
        </svg>
        {/* Upstream: the rings stay laid out while collapsed, only invisible, on their own timing: they appear
            once the berth has opened enough to hold them, and are gone before it closes. */}
        <motion.div
          className="rings"
          initial={false}
          animate={{ opacity: expanded ? 1 : 0 }}
          transition={{ duration: expanded ? 0.18 : 0.1, delay: expanded ? 0.12 : 0, ease: "easeOut" }}
          style={{ pointerEvents: expanded ? undefined : "none" }}
        >
          {entries.map((e, index) => {
            const second = e.second;
            const clock = settings.showsWindowClock && e.headline ? elapsedFraction(e.headline) : null;
            const isSel = selected === e.id;
            // Upstream `labelBeside`: a floating horizontal rail with "Figures beside the rings" puts the figure right of
            // its ring, at exactly its budgeted width, so a short "0%" does not slide the ring (the hit testing steps in
            // budgeted units). Beside, it always follows the ring, whatever "Label above ring" says (upstream #73).
            const beside = D.labelsBeside(axis, docked);
            const money = !e.headline && e.usage.creditRemaining;
            const figure = e.headline ? percentText(e.headline, settings.showsRemaining)
              : money && /^[A-Z]{3}$/.test(money.currency) ? new Intl.NumberFormat(intlLocale(), { style: "currency", currency: money.currency, currencyDisplay: "narrowSymbol",
                notation: "compact", maximumFractionDigits: 2 }).format(money.amount) : "—";
            const label = D.showsPercentages(axis) ? (
              <div
                className="percent"
                style={{
                  ...(beside ? { width: D.percentTextWidth, textAlign: "left" as const } : null),
                  fontSize: D.percentFontSize * Math.min(1, 5 / figure.length),
                  height: D.percentTextHeight,
                  lineHeight: `${D.percentTextHeight}px`,
                  color: isSpent(e.headline) ? pulseColors(settings.light).exhausted : ink(settings.light, e.headline || money ? 1 : 0.4),
                  opacity: refreshing.has(e.account) ? 0.4 : 1,
                }}
              >
                {figure}
              </div>
            ) : null;
            return (
              <div
                key={e.id}
                className="item"
                role="img"
                aria-label={e.headline || money ? `${e.title} · ${figure}` : e.title}
                style={{
                  position: "absolute",
                  left: shown.w / 2 + shown.items[index][0],
                  top: shown.h / 2 + shown.items[index][1],
                  transform: "translate(-50%, -50%)",
                  flexDirection: beside ? "row" : "column",
                  gap: D.ringToTextSpacing,
                  [vertical ? "height" : "width"]: D.itemLength(axis, docked),
                }}
              >
                {D.labelLeads && !beside && label}
                <motion.div animate={{ scale: isSel ? 1.06 : 1 }} transition={spring(0.28, 0.84)}>
                  <Ring
                    provider={e.icon}
                    usedFraction={e.headline?.usedFraction ?? null}
                    hasReading={!!e.headline || !!e.usage.creditBalance}
                    isSpent={isSpent(e.headline)}
                    showsRemaining={settings.showsRemaining}
                    keepsExhaustedRingFilled={settings.keepsExhaustedRingFilled}
                    diameter={D.ringDiameter}
                    lineWidth={D.ringLineWidth}
                    scale={metrics.scale}
                    isRefreshing={refreshing.has(e.account)}
                    isBusy={activity.busy.includes(e.account)}
                    animatesActivity={expanded && settings.animatesActivity}
                    chosenTint={settings.tints[e.account] ?? null}
                    windowClockFraction={clock == null ? null : settings.clockRemaining ? 1 - clock : clock}
                    highlight={isSel}
                    secondFraction={second?.usedFraction ?? null}
                    secondIsSpent={isSpent(second)}
                    secondDiameter={D.secondRingDiameter}
                    secondLineWidth={D.secondRingLineWidth}
                    warningAt={settings.warningAt}
                  />
                </motion.div>
                {(!D.labelLeads || beside) && label}
              </div>
            );
          })}
        </motion.div>
      </div>

      <AnimatePresence>
        {selectedEntry && stored && (
          <motion.div
            key="card"
            className="card-host"
            // Windows difference: keep opacity in Motion’s JS frame pass. WAAPI cancellation during
            // a ring swap briefly exposed the underlying opacity (0 or 1), which the native clip
            // sampler then applied a frame later as a clear hole or a flash after the exit.
            style={{ position: "absolute", ...cardStyle(selectedIndex), transformOrigin: revealOrigin(selectedIndex), opacity: cardOpacity }}
            onUpdate={wakeNativeShapes}
            initial={{ opacity: 0, scale: 0.88, ...slide }}
            animate={{ opacity: 1, scale: 1, x: 0, y: 0 }}
            exit={{ opacity: 0, scale: 0.88, ...slide }}
            transition={spring(0.28, 0.84)}
          >
            <Card
              usage={selectedEntry.usage}
              icon={selectedEntry.icon}
              title={selectedEntry.title}
              edge={edge}
              metrics={metrics}
              pointerCenter={pointerCentre(selectedIndex)}
              showsRemaining={settings.showsRemaining}
              warningAt={settings.warningAt}
              usesGlass={settings.usesGlass}
              glassTransparency={settings.glassTransparency}
              nativeBackdrop={nativeBackdrop}
              maxHeight={cardRoom()}
              settings={stored}
              parts={parts}
              spendRevision={spendRevision}
              lastStep={selectedEntry.account === "codex" && parts.lastStep && readsSpend ? activity.lastStep : null}
              showsSpend={!!ledgerProvider || showsPromptCache}
              showsValue={readsSpend && !!selectedProvider && (spendProviders.has(selectedProvider) || selectedProvider === "antigravity")}
              onHeight={(h) => setCardHeight((old) => (old != null && Math.abs(old - h) < 0.5 ? old : h))}
            />
          </motion.div>
        )}
      </AnimatePresence>
      <span hidden>{ringCentreAcross}</span>
    </div>
    </GlassLook.Provider>
    </LightPanel.Provider>
  );
}
