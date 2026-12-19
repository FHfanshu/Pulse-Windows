import { windowName } from "../../shared/copy";
import { t } from "../../shared/i18n";
import { accountId, type ProviderUsage } from "../../shared/model";
import { curveWindow, QuotaCurve, spans } from "../../shared/QuotaCurve";
import { updateSettings, type AppSettings, type CurveSpan } from "../../shared/settings";
import { Segmented, Select } from "../controls";
import { Group, Row } from "../Group";
import { withEntry } from "./store";

export function AccountQuotaCurve({ usage, settings }: { usage: ProviderUsage; settings: AppSettings }) {
  const id = accountId(usage.account);
  const window = curveWindow(usage, settings);
  if (!window) return null;
  return (
    <Group>
      <Row title={t("Usage curve")} wrap>
        <Segmented label={t("Usage curve")} value={settings.quotaCurveSpans?.[id] || "currentWindow"}
          options={(Object.keys(spans) as CurveSpan[]).map(value => ({ value, label: t(spans[value]) }))}
          onChange={span => updateSettings({ quotaCurveSpans: withEntry(settings.quotaCurveSpans, id, span) })} />
      </Row>
      {usage.windows.length > 1 && <Row title={t("Limit")}>
        <Select label={t("Limit")} value={window.id}
          options={usage.windows.map(w => ({ value: w.id, label: windowName(w) }))}
          onChange={v => updateSettings({ quotaCurveWindows: withEntry(settings.quotaCurveWindows, id, v) })} />
      </Row>}
      <QuotaCurve usage={usage} settings={settings} />
    </Group>
  );
}
