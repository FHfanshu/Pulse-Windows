// Ported from upstream Settings/EstimatedValueGroup.swift: what each limit is worth in money. The only inferred
// figure in the app, so it gets its own group and says plainly where it came from. The estimate itself is
// `pulse_core::spend::budget` (`estimated_value` in src-tauri/src/account_ipc.rs).
import { useEffect, useState } from "react";
import { windowName } from "../../shared/copy";
import { t } from "../../shared/i18n";
import type { ProviderUsage } from "../../shared/model";
import { approximate, estimatedValue, type WindowEstimate } from "../../shared/spend";
import { Group, Row } from "../Group";
import { pc } from "./meta";

export { approximate };

export function EstimatedValueGroup({ id, usage, readsTokenSpend }: {
  id: string;
  usage: ProviderUsage | undefined;
  readsTokenSpend: boolean;
}) {
  const [result, setResult] = useState<{ id: string; observed: string | null; estimates: WindowEstimate[] } | null>(null);
  const observed = usage?.observedAt ?? null;
  const antigravity = usage?.account.provider === "antigravity";
  const canEstimate = readsTokenSpend && usage?.state.kind === "live" && !usage.isCached && observed !== null;

  useEffect(() => {
    if (!canEstimate) {
      setResult(null);
      return;
    }
    let live = true;
    estimatedValue(id, false)
      .then((estimates) => { if (live) setResult({ id, observed, estimates }); })
      .catch(() => { if (live) setResult(null); });
    return () => { live = false; };
  }, [id, canEstimate, observed]);

  const estimates = canEstimate && result?.id === id && result.observed === observed ? result.estimates : [];
  const rows = (usage?.windows ?? []).flatMap((w) => {
    const e = estimates.find((x) => x.window === w.id);
    return e ? [{ window: w, estimate: e }] : [];
  });
  if (rows.length === 0) return null;

  return (
    <div className="pane-stack tight">
      <Group title={t("Estimated value")}>
        {rows.map(({ window, estimate }) =>
          estimate.elsewhere ? (
            // A window seen spent off this PC keeps its row, saying why there is no figure.
            <Row key={window.id} title={windowName(window)} subtitle={pc("Also used somewhere this Mac's logs can't see")}>
              <span className="value-text">{t("Not estimated")}</span>
            </Row>
          ) : (
            <Row key={window.id} title={windowName(window)} subtitle={t("%@ used so far", approximate(estimate.spent))}>
              {/* Just what the whole window is worth: the remainder is only the other two numbers subtracted. */}
              <span className="value-strong">{approximate(estimate.full)}</span>
            </Row>
          ),
        )}
      </Group>
      <p className="footnote">
        {antigravity
          ? t("Each estimate divides this PC's spend on the group's models by the usage percentage at the time of the quota reading. Usage elsewhere can make the estimate too low.")
          : pc("An estimate, not a reported figure: what this Mac spent since each window opened, divided by the percentage the provider says is used. When the percentage rises while this Mac spends nothing, the account is being used elsewhere — another computer, or the website — and that window isn't estimated until it resets. If both are in use at once, the figure reads low. Windows with too little use to extrapolate from are left out.")}
      </p>
    </div>
  );
}
