import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { changeDisplayCurrency, currencies, parseManualRate, useDisplayCurrency, type DisplayCurrency } from "../../shared/currency";
import { t } from "../../shared/i18n";
import { intlLocale } from "../../shared/spend";
import { Select } from "../controls";
import { Group, Row } from "../Group";

const ATTRIBUTION = "https://www.exchangerate-api.com";

function rateText(rate: number | null) {
  return rate === null ? "" : new Intl.NumberFormat(intlLocale(), { useGrouping: false, maximumFractionDigits: 4 }).format(rate);
}

export function CurrencyGroup() {
  const { state, failed } = useDisplayCurrency();
  const currency = state?.currency ?? "USD";
  const manualRate = state?.manualRate ?? null;
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  useEffect(() => { setDraft(manualRate === null ? "" : String(manualRate)); }, [currency, manualRate]);

  const labels: Record<DisplayCurrency, string> = {
    USD: `${t("US dollar")} ($)`, CNY: `${t("Chinese yuan")} (¥)`, HKD: `${t("Hong Kong dollar")} (HK$)`,
    TWD: `${t("New Taiwan dollar")} (NT$)`, JPY: `${t("Japanese yen")} (¥)`, KRW: `${t("South Korean won")} (₩)`,
    RUB: `${t("Russian rouble")} (₽)`,
  };
  const updated = state?.updatedAt == null ? null : new Intl.DateTimeFormat(intlLocale(), {
    year: "numeric", month: "short", day: "numeric",
  }).format(state.updatedAt * 1000);
  const rateSubtitle = manualRate !== null ? t("Your rate is used. Clear the field to use the day's rate.")
    : updated !== null ? t("The day's rate, updated %@. Type a rate to use your own.", updated)
    : t("No rate yet, so estimates stay in US dollars. Type a rate, or wait for the day's.");

  async function save(change: Parameters<typeof changeDisplayCurrency>[0]) {
    setBusy(true);
    setError(undefined);
    try {
      await changeDisplayCurrency(change);
    } catch {
      setError(t("Could not save currency settings."));
    } finally {
      setBusy(false);
    }
  }

  function commitRate() {
    if (!state || busy || currency === "USD") return;
    if (draft === String(manualRate ?? "")) {
      setError(undefined);
      return;
    }
    const rate = parseManualRate(draft);
    if (rate === undefined) {
      setError(t("Enter a positive exchange rate up to 100,000."));
      return;
    }
    setError(undefined);
    if (rate === manualRate) return;
    void save(rate === null ? { action: "clearRate", currency } : { action: "setRate", currency, rate });
  }

  return (
    <Group title={t("Currency")}>
      <Row title={t("Show estimates in")} subtitle={t("For amounts estimated from API prices. Balances a provider reports keep its currency.")} wrap>
        <Select
          label={t("Show estimates in")}
          value={currency}
          options={currencies.map((value) => ({ value, label: labels[value] }))}
          disabled={busy || !state}
          onChange={(currency) => void save({ action: "select", currency })}
        />
      </Row>
      {currency !== "USD" && (
        <>
          <Row title={t("Exchange rate")} subtitle={rateSubtitle} wrap>
            <span className="secondary">1 USD =</span>
            <input
              className="text-field narrow"
              inputMode="decimal"
              aria-label={t("Exchange rate")}
              placeholder={rateText(state?.fetchedRate ?? null)}
              value={draft}
              disabled={busy}
              onChange={(event) => setDraft(event.target.value)}
              onBlur={commitRate}
              onKeyDown={(event) => { if (event.key === "Enter") event.currentTarget.blur(); }}
            />
            <span className="secondary">{currency}</span>
          </Row>
          <Row title={t("Rate source")}>
            <a className="btn" href={ATTRIBUTION} onClick={(event) => {
              event.preventDefault();
              void invoke("open_url", { url: ATTRIBUTION }).catch(() => setError(t("Could not open the rate source.")));
            }}>
              Rates By Exchange Rate API
            </a>
          </Row>
        </>
      )}
      {(failed || error) && <div className="row" role="alert"><div className="row-subtitle error">
        {error ?? t("Could not read currency settings.")}
      </div></div>}
    </Group>
  );
}
