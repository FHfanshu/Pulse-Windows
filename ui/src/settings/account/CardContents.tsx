import { useCardSpendProviders, spendProviders } from "../../panel/cardLedgers";
import { t } from "../../shared/i18n";
import { cardParts, recordsAccount, updateSettings, type AppSettings, type CardPart } from "../../shared/settings";
import { Group } from "../Group";
import { ToggleRow } from "../panes/ToggleRow";
import { withEntry } from "./store";

export function CardContents({ id, provider, settings }: { id: string; provider: string; settings: AppSettings }) {
  const available = useCardSpendProviders();
  const choices: [CardPart, string, boolean?][] = [
    ["plan", "Plan"], ["updated", "Update time"], ["forecast", "Forecast"], ["usageCurve", "Usage curve"],
  ];
  if (["copilot", "trustedRouter", "cursor", "dimAgent", "qoder", "workBuddy"].includes(provider)) choices.push(["amounts", "Quota amounts"]);
  if (provider === "claudeCode") choices.push(["productShare", "This week by product"]);
  if (id === "codex") choices.push(["resetCredits", "Limit reset credits"]);
  if (id === "codex") choices.push(["lastStep", "Last step", true]);
  if (spendProviders.has(provider) || provider === "antigravity") choices.push(["value", "Estimated value", true]);
  if (available.has(provider) && recordsAccount(settings, provider) === id) {
    choices.push(["figures", "Token figures", true], ["chart", "Usage chart", true], ["topModel", "Top model", true], ["cacheHitRate", "Cache hit rate", true]);
    if (provider === "claudeCode") choices.push(["promptCache", "Prompt cache", true]);
  }
  const current = cardParts(settings, id);
  const count = choices.filter(([part]) => current[part]).length;
  return (
    <details className="disclosure card-contents">
      <summary>{t("Card contents")} · {t("%@ of %@ shown.", count, choices.length)}</summary>
      <Group>
        {choices.map(([part, title, local]) =>
          <ToggleRow key={part} title={title} subtitle={part === "resetCredits" ? "Asks Codex's app server on every refresh." : local && !settings.readsTokenSpend ? "Needs Token spend on." : undefined}
            checked={!!current[part]} onChange={enabled => updateSettings({
              cardParts: withEntry(settings.cardParts, id, { ...settings.cardParts?.[id], [part]: enabled }),
            })} />)}
      </Group>
    </details>
  );
}
