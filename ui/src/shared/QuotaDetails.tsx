import { t } from "./i18n";
import { formatResetTime } from "./copy";
import { intlLocale } from "./spend";
import type { ProviderUsage, UsageWindow } from "./model";

export function resetCreditText(usage: ProviderUsage) {
  const credits = usage.resetCredits;
  if (!credits) return null;
  const at = credits.expiries.find(iso => Date.parse(iso) > Date.now());
  return at ? t("%@ available · Next expiry %@", credits.count, formatResetTime(new Date(at))) : t("%@ available", credits.count);
}

export function quotaAmount(w: UsageWindow, remaining: boolean) {
  const a = w.amounts;
  if (!a) return null;
  const value = remaining ? a.remaining : a.used;
  if (value === null) return null;
  const format = new Intl.NumberFormat(intlLocale(), a.currency
    ? { style: "currency", currency: a.currency, maximumFractionDigits: 4 } : { maximumFractionDigits: 2 });
  return format.format(value) + " / " + format.format(a.limit);
}

const colours = ["#e08052", "#5192fa", "#39b693", "#aa88f3"];
export function ProductShare({ usage, compact = false }: { usage: ProviderUsage; compact?: boolean }) {
  const rows = usage.productShare;
  if (!rows?.length) return null;
  return (
    <div style={{ fontSize: compact ? 11 : 12, padding: compact ? 0 : "12px 16px" }}>
      <div style={{ fontWeight: 500 }}>{t("This week by product")}</div>
      <div aria-hidden style={{ display: "flex", overflow: "hidden", borderRadius: 5, gap: 1, height: 7, margin: "8px 0", background: "rgba(128,128,128,.15)" }}>
        {rows.map((row, i) => <span key={i} style={{ width: row.percent + "%", background: colours[i] }} />)}
      </div>
      <div style={{ display: "flex", flexWrap: "wrap", gap: "4px 12px" }}>
        {rows.map((row, i) =>
          <span key={i} style={{ overflowWrap: "anywhere" }}>
            <span aria-hidden style={{ color: colours[i] }}>● </span>{row.name} {row.percent.toLocaleString(intlLocale(), { maximumFractionDigits: 1 })}%
          </span>)}
      </div>
    </div>
  );
}
