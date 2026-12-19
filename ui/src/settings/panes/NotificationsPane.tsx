import { t } from "../../shared/i18n";
import { invoke } from "@tauri-apps/api/core";
import { updateSettings, type AppSettings } from "../../shared/settings";
import { Button, Select } from "../controls";
import { Group, Row } from "../Group";
import { ToggleRow } from "./ToggleRow";

/** Upstream `AlertThreshold`: off, or the share of a limit at which to speak up. 0 stands for off. */
const steps = [0, 75, 80, 90, 95].map((v) => ({ value: v, label: v === 0 ? t("Off") : `${v}%` }));
const ringThresholds = [60, 70, 75, 80, 85, 90].map((v) => ({ value: v, label: `${v}%` }));

/**
 * What Pulse may say unprompted (upstream `NotificationsPane`). Every switch starts off; the rules that
 * decide when each one speaks live in `pulse_core::alerts` (limits), `pulse_core::outage` (a service is
 * down) and `pulse_core::recap::periods::notice` (a recap is ready).
 *
 * The low-balance line is per account and lives in the account pane (`LowBalanceGroup`), as upstream's does.
 * Windows has no notification permission to ask for, so upstream's "Notifications need the bundled app" and
 * "Turned off for Pulse in System Settings" subtitles do not apply: a toast the user has muted in Windows
 * Settings is simply not shown, and the sound is Windows' own per-app switch.
 */
export function NotificationsPane({ settings }: { settings: AppSettings }) {
  const threshold = settings.alertThreshold ?? 0;
  const panelOff = !settings.isPanelVisible;
  return (
    <div className="pane-stack">
      <Group title={t("Warnings")}>
        <Row
          title={t("Turn red at")}
          subtitle={t("Where a ring stops being amber. A spent limit is red whatever this says.")}
          disabled={panelOff}
        >
          <Select
            label={t("Turn red at")}
            disabled={panelOff}
            value={settings.warningThreshold}
            options={ringThresholds}
            onChange={(warningThreshold) => updateSettings({ warningThreshold })}
          />
        </Row>
        <ToggleRow
          title="Alert colour when docked"
          subtitle="Off keeps the collapsed rail neutral even when a limit needs attention."
          checked={settings.dockShowsAlertColor}
          disabled={panelOff}
          onChange={(dockShowsAlertColor) => updateSettings({ dockShowsAlertColor })}
        />
        <Row title={t("Warn at")} subtitle={t("Notify when a limit passes this, and again when it is spent.")}>
          <Select
            label={t("Warn at")}
            value={threshold}
            options={steps}
            onChange={(v) => updateSettings({ alertThreshold: v === 0 ? null : v })}
          />
        </Row>
        <ToggleRow
          title="When a limit comes back"
          subtitle="Only for one you were warned about."
          checked={settings.alertsOnReset}
          // Nothing to fire about: a reset is only announced for a window that was mentioned on the way up.
          disabled={threshold === 0}
          onChange={(alertsOnReset) => updateSettings({ alertsOnReset })}
        />
        <ToggleRow
          title="When a reading stops arriving"
          subtitle="After several failed checks in a row, once per outage."
          checked={settings.alertsOnFailure}
          onChange={(alertsOnFailure) => updateSettings({ alertsOnFailure })}
        />
        <ToggleRow
          title="When a service is down"
          subtitle="From the status pages of enabled providers."
          checked={settings.alertsOnOutage}
          // The status pages, not the readings: an outage already under way is said now (the app checks
          // them itself when this changes), and switching off forgets what was said.
          onChange={(alertsOnOutage) => updateSettings({ alertsOnOutage })}
        />
        <ToggleRow
          title="When a recap is ready"
          subtitle="Last month's recap, at the start of the month. Needs Token spend reading."
          checked={settings.alertsOnRecap}
          // The month is only known from records Pulse has read, but a switch that is on can always be
          // turned off, whatever Token spend reading says.
          disabled={!settings.readsTokenSpend && !settings.alertsOnRecap}
          onChange={(alertsOnRecap) => updateSettings({ alertsOnRecap })}
        />
      </Group>
      <Group title="Codex">
        <ToggleRow title="Before a weekly limit resets"
          subtitle="1 day and 1 hour before, if some of it is left. Codex only for now."
          checked={settings.alertsBeforeWeeklyReset ?? false}
          onChange={alertsBeforeWeeklyReset => updateSettings({ alertsBeforeWeeklyReset })} />
        <ToggleRow title="Before a limit reset credit expires"
          subtitle="Codex: 1 day and 1 hour before each one expires. While this is on, Pulse reads them on every Codex refresh."
          checked={settings.alertsBeforeCreditExpiry ?? false}
          onChange={alertsBeforeCreditExpiry => updateSettings({ alertsBeforeCreditExpiry })} />
      </Group>
      <Group>
        <Row title={t("Test notification")}>
          <Button onClick={() => void invoke("test_notification")}>{t("Send")}</Button>
        </Row>
      </Group>
    </div>
  );
}
