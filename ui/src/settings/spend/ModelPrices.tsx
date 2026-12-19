import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { t } from "../../shared/i18n";
import { moneyExact, type ModelSpendSummary, type SpendAgent } from "../../shared/spend";
import { Button } from "../controls";
import { Group, Row } from "../Group";

interface Rate {
  input: number;
  output: number;
  cacheRead: number | null;
  cacheWrite: number | null;
}

interface PriceSettings {
  custom: Record<string, Rate>;
  defaultRate: { price: Rate; source: "modelsDev" | "makerPage" } | null;
  maxRate: number;
}

type Change =
  | { action: "set"; rawIds: string[]; price: Rate }
  | { action: "restore"; rawIds: string[] }
  | { action: "restoreAll" };

const fields = [
  ["input", "Input"], ["output", "Output"], ["cacheRead", "Cached"], ["cacheWrite", "Cache write"],
] as const;

type Draft = Record<keyof Rate, string>;

function entered(draft: Draft, maxRate: number): Rate | null {
  const values = fields.map(([field]) => {
    const text = draft[field].trim();
    if (!text) return null;
    const value = text.replace(/^\$/, "").replace(",", ".");
    return /^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i.test(value) ? Number(value) : NaN;
  });
  const [input, output, cacheRead, cacheWrite] = values;
  if (input === null || output === null || values.some((value) => value !== null && !(value >= 0 && value <= maxRate))) return null;
  return { input, output, cacheRead, cacheWrite };
}

function formatRate(price: Rate) {
  return fields.flatMap(([field, label]) => {
    const value = price[field];
    return value === null ? [] : [`${t(label)} ${moneyExact(value, "USD")}`];
  }).join(" · ");
}

function usePrices(rawIds: string[], agents: SpendAgent[]) {
  const [settings, setSettings] = useState<PriceSettings>();
  const [readFailed, setReadFailed] = useState(false);
  const [saveFailed, setSaveFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);

  useEffect(() => {
    const subscription = listen("spend-changed", () => setRevision((value) => value + 1)).catch(() => undefined);
    return () => { void subscription.then((stop) => stop?.()); };
  }, []);

  useEffect(() => {
    let active = true;
    void invoke<PriceSettings>("get_custom_model_prices", { rawIds, agents }).then((result) => {
      if (active) {
        setSettings(result);
        setReadFailed(false);
      }
    }).catch(() => { if (active) setReadFailed(true); });
    return () => { active = false; };
  }, [rawIds, agents, revision]);

  async function save(change: Change) {
    setBusy(true);
    setSaveFailed(false);
    try {
      await invoke("save_custom_model_prices", { change });
      setRevision((value) => value + 1);
      return true;
    } catch {
      setSaveFailed(true);
      return false;
    } finally {
      setBusy(false);
    }
  }

  return { settings, busy, readFailed, saveFailed, save };
}

export function ModelPrices({ model }: { model: ModelSpendSummary }) {
  const rawIds = model.rawIds;
  const agents = model.agents.map(({ agent }) => agent);
  return rawIds.length > 0 && <ModelPriceGroup key={JSON.stringify([model.name, rawIds])} rawIds={rawIds} agents={agents} />;
}

function ModelPriceGroup({ rawIds, agents }: { rawIds: string[]; agents: SpendAgent[] }) {
  const { settings, busy, readFailed, saveFailed, save } = usePrices(rawIds, agents);
  const [draft, setDraft] = useState<Draft | null>(null);
  const custom = settings?.custom ?? {};
  const overrides = rawIds.filter((id) => Object.prototype.hasOwnProperty.call(custom, id)).map((id) => custom[id]);
  const allCustom = overrides.length === rawIds.length;
  const defaultRate = settings?.defaultRate;
  const example = overrides[0] ?? defaultRate?.price;
  const mixed = overrides.length > 0 && (!allCustom || overrides.some((rate) => fields.some(([field]) => rate[field] !== example?.[field])));
  const source = mixed ? t("Some model IDs use different rates.")
    : allCustom ? t("Set by you. Every amount for this model uses it.")
    : defaultRate?.source === "modelsDev" ? t("The published rate, from models.dev.")
    : defaultRate?.source === "makerPage" ? t("The rate on the maker's own price page.")
    : settings ? t("No published price, so its tokens are counted without money. Set one to price them.")
    : t("Reading prices…");
  const price = draft && settings && entered(draft, settings.maxRate);

  async function apply() {
    if (price && !busy && !readFailed && await save({ action: "set", rawIds, price })) setDraft(null);
  }

  return (
    <Group title={t("Price")}>
      <Row title={t("Per million tokens")} subtitle={example && !mixed ? formatRate(example) : undefined} wrap>
        {!draft && settings && !readFailed && <>
          <Button disabled={busy} onClick={() => setDraft({
            input: String(example?.input ?? ""), output: String(example?.output ?? ""),
            cacheRead: String(example?.cacheRead ?? ""), cacheWrite: String(example?.cacheWrite ?? ""),
          })}>{example ? t("Change…") : t("Set a price…")}</Button>
          {overrides.length > 0 && (
            <Button disabled={busy} onClick={() => void save({ action: "restore", rawIds })}>{t("Restore default")}</Button>
          )}
        </>}
      </Row>
      {readFailed ? <PriceError message={t("Could not read model prices.")} /> : <Row title={source} />}
      {draft && fields.map(([field, label]) => (
        <Row key={field} title={t(label)} subtitle={field.startsWith("cache") ? t("Optional") : undefined} wrap>
          <input
            className="text-field narrow"
            inputMode="decimal"
            aria-label={t(label)}
            value={draft[field]}
            disabled={busy}
            onChange={(event) => setDraft({ ...draft, [field]: event.target.value })}
            onKeyDown={(event) => { if (event.key === "Enter") void apply(); }}
          />
        </Row>
      ))}
      {draft && (
        <Row title={t("US dollars per million tokens. A cache rate left empty is charged at the input rate.")} wrap>
          <Button disabled={busy} onClick={() => setDraft(null)}>{t("Cancel")}</Button>
          <Button disabled={busy || readFailed || !price} onClick={() => void apply()}>{t("Save")}</Button>
        </Row>
      )}
      {saveFailed && <PriceError message={t("Could not save model prices.")} />}
    </Group>
  );
}

function PriceError({ message }: { message: string }) {
  return <div className="row" role="alert"><div className="row-subtitle error">{message}</div></div>;
}

const noIds: string[] = [];
const noAgents: SpendAgent[] = [];

/** Mount on the combined Token spend page. */
export function CustomModelPrices() {
  const { settings, busy, readFailed, saveFailed, save } = usePrices(noIds, noAgents);
  const entries = Object.entries(settings?.custom ?? {});
  if (!entries.length && !readFailed) return null;
  return (
    <Group title={t("Prices you set")}>
      {entries.map(([id, price]) => (
        <Row key={id} title={id} subtitle={formatRate(price)} wrap>
          <Button disabled={busy || readFailed} onClick={() => void save({ action: "restore", rawIds: [id] })}>
            {t("Restore default")}
          </Button>
        </Row>
      ))}
      {entries.length > 1 && (
        <Row title={t("Restore every default")}>
          <Button disabled={busy || readFailed} onClick={() => void save({ action: "restoreAll" })}>{t("Restore all")}</Button>
        </Row>
      )}
      {readFailed && <PriceError message={t("Could not read model prices.")} />}
      {saveFailed && <PriceError message={t("Could not save model prices.")} />}
    </Group>
  );
}
