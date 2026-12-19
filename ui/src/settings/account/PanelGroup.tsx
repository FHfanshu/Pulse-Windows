// Ported from upstream Settings/AccountPanelGroup.swift. The bot-mark rows (Animated mark, personality, colour,
// shape) are not ported: the animated mark is removed from this port by decision (docs/SPEC.md §2).
import { useEffect, useRef, useState } from "react";
import { windowName } from "../../shared/copy";
import { useCardSpendProviders } from "../../panel/cardLedgers";
import { providerNames } from "../../panel/Icon";
import { modelGroups } from "../../panel/slots";
import { t } from "../../shared/i18n";
import type { ProviderUsage } from "../../shared/model";
import { recordsAccount, updateSettings, type AppSettings } from "../../shared/settings";
import { Segmented, Select, TextField } from "../controls";
import { Group, Row } from "../Group";
import { ToggleRow } from "../panes/ToggleRow";
import { metaOf, pc } from "./meta";
import { setDetailedCard, setEnabled, setPinnedWindow, setRingTint, setSplit, withEntry } from "./store";

/** Upstream `RingTint.suggestions.first`: a visibly chosen colour to land on when Custom is picked. */
const FIRST_SUGGESTION = "#4099FF";

/** An account's Panel card: whether it is on the rail, which limit its ring follows, its detailed card, and its ring colour. */
export function PanelGroup({ id, provider, primary, settings, usage }: {
  id: string;
  provider: string;
  primary: boolean;
  settings: AppSettings;
  usage: ProviderUsage | undefined;
}) {
  const enabled = settings.enabledAccounts.includes(id);
  const [failed, setFailed] = useState(false);
  const hasRecords = useCardSpendProviders().has(provider) && recordsAccount(settings, provider) === id;
  const meta = metaOf(provider);
  const tint = settings.ringTints[id] ?? null;
  const groups = usage && (meta.splitsByModelGroup || provider === "magpie") && settings.splitAccounts.includes(id) ? modelGroups(usage) : [];
  const hidden = settings.hiddenGroups?.[id] ?? [];
  const shown = groups.filter(name => !hidden.includes(name));

  return (
    <Group title={t("Panel")}>
      {(primary || provider === "extension") && <Row title={t("Account name")}>
        <TextField label={t("Account name")} value={settings.accountNames?.[id] ?? ""} placeholder={settings.extraAccounts.find(a => a.id === id)?.name ?? providerNames[provider]}
          onCommit={value => {
            if (value.trim() !== (settings.accountNames?.[id] ?? "")) {
              void updateSettings({ accountNames: withEntry(settings.accountNames, id, value.trim() || null) });
            }
          }} />
      </Row>}
      <ToggleRow
        title="Show in panel"
        checked={enabled}
        subtitle={failed ? "Could not save this change. Try again." : undefined}
        disabled={enabled && settings.enabledAccounts.length === 1 && provider !== "extension"}
        onChange={on => { setFailed(false); void setEnabled(settings, id, on).catch(() => setFailed(true)); }}
      />
      <RingWindowRow id={id} settings={settings} usage={usage} />
      {provider === "qoder" && <ToggleRow
        title="Show each part of the credits"
        subtitle="Plan credits, a top-up pack and dedicated credits are spent separately. The total can look ample while one of them is nearly gone."
        checked={settings.splitAccounts.includes(id)}
        onChange={on => void setSplit(settings, id, on)}
      />}
      {(meta.splitsByModelGroup || provider === "magpie") && (
        <ToggleRow
          title={provider === "magpie" ? "A ring for each account" : "A ring for each model group"}
          subtitle={provider === "magpie" ? "Up to eight accounts with quota windows." : "Each group has its own allowance."}
          checked={settings.splitAccounts.includes(id)}
          onChange={(on) => void setSplit(settings, id, on)}
        />
      )}
      {groups.length > 1 && groups.length <= (provider === "magpie" ? 8 : 3) && groups.map(name =>
        <ToggleRow key={name} title={name} checked={!hidden.includes(name) || !shown.length}
          disabled={shown.length === 1 && shown[0] === name}
          onChange={on => updateSettings({ hiddenGroups: withEntry(settings.hiddenGroups, id,
            on ? hidden.filter(v => v !== name) : [...(shown.length ? hidden : []), name]) })} />)}
      <Row
        title={t("Ring colour")}
        // Which state it is in, said outright: a colour well always shows *a* colour, so on its own it cannot
        // tell "automatic" from "they picked green".
        subtitle={tint == null ? t("Coloured by how much is left.") : t("A colour of your own, whatever the usage.")}
      >
        <Segmented
          label={t("Ring colour")}
          value={tint == null ? "automatic" : "custom"}
          options={[
            { value: "automatic", label: t("Automatic") },
            { value: "custom", label: t("Custom") },
          ]}
          // Switching on lands on something visibly chosen rather than on the colour the automatic mode happened to show.
          onChange={(v) => void setRingTint(settings, id, v === "custom" ? FIRST_SUGGESTION : null)}
        />
      </Row>
      {/* Only when there is a colour to change. Shown otherwise it is a control that contradicts the row above it. */}
      {tint != null && (
        <Row title={t("Colour")} subtitle={tint.toUpperCase()}>
          <ColourWell value={tint} label={t("Colour")} onCommit={(hex) => void setRingTint(settings, id, hex)} />
        </Row>
      )}
      <ToggleRow
        title="Detailed card"
        subtitle={detailedCardSubtitle(hasRecords ? "transcripts" : null)}
        checked={settings.detailedCards.includes(id)}
        onChange={(on) => void setDetailedCard(settings, id, on)}
      />
    </Group>
  );
}

/**
 * Which of the provider's limits the rail's ring shows. The options are whatever the provider is reporting right
 * now, so the list changes as limits come and go. A pin that stops matching falls back to the automatic choice.
 */
function RingWindowRow({ id, settings, usage }: { id: string; settings: AppSettings; usage: ProviderUsage | undefined }) {
  const windows = usage?.windows ?? [];
  const pinned = settings.pinnedWindows[id];
  const shown = windows.some((w) => w.id === pinned) ? pinned : "";
  return (
    <Row title={t("Ring shows")} subtitle={t("Which limit the rail's ring tracks.")}>
      <Select
        label={t("Ring shows")}
        value={shown}
        disabled={windows.length === 0}
        options={[
          { value: "", label: t(windows.some(w => w.kind.type === "fiveHour") ? "5-hour limit first" : "Automatic") },
          ...windows.map((w) => ({ value: w.id, label: windowName(w) })),
        ]}
        onChange={(v) => void setPinnedWindow(settings, id, v || null)}
      />
    </Row>
  );
}

/** What the detailed card adds, said the way it will happen (upstream `detailedCardSubtitle`). */
export function detailedCardSubtitle(history: "transcripts" | null): string {
  return history === "transcripts"
    ? pc("Adds the plan, when the figures were read and, with Token spend on, this Mac's recent activity.")
    : t("Adds the plan and when the figures were read.");
}

/** The system colour picker, committed shortly after the last change rather than on every drag step. */
function ColourWell({ value, label, onCommit }: { value: string; label: string; onCommit: (hex: string) => void }) {
  const [draft, setDraft] = useState(value);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => setDraft(value), [value]);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  return (
    <input
      type="color"
      className="colour-well"
      aria-label={label}
      value={/^#[0-9a-f]{6}$/i.test(draft) ? draft.toLowerCase() : "#4099ff"}
      onChange={(e) => {
        const hex = e.target.value.toUpperCase();
        setDraft(hex);
        window.clearTimeout(timer.current);
        timer.current = window.setTimeout(() => onCommit(hex), 150);
      }}
    />
  );
}
