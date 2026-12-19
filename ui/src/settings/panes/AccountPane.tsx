// Ported from upstream Settings/AccountPane.swift: one account's pane, its cards in order. What each card says and
// does is in ui/src/settings/account/.
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { AntigravityFolders } from "../account/AntigravityFolders";
import { CardContents } from "../account/CardContents";
import { QoderCredits } from "../account/AccountHistoryGroup";
import { AccountQuotaCurve } from "../account/AccountQuotaCurve";
import { t } from "../../shared/i18n";
import { ExtensionMetrics } from "../../shared/QuotaCurve";
import { useUsage, type AppSettings, type ProviderInfo } from "../../shared/settings";
import { AccountsGroup } from "../account/AccountsGroup";
import "../account/account.css";
import { ConnectionGroup } from "../account/ConnectionGroup";
import { BalanceBasisRow, BalanceBudgetRow, LowBalanceRow } from "../account/ConnectionRows";
import {
  AccountHistoryGroup,
  DeepSeekConsoleGroup,
  OpenCodeConsoleGroup,
  ServiceStatusGroup,
  WindowStarterGroup,
} from "../account";
import { DiagnosticsGroup } from "../account/DiagnosticsGroup";
import { EstimatedValueGroup } from "../account/EstimatedValueGroup";
import { LiveUsageGroup } from "../account/LiveUsageGroup";
import { accountParts, metaOf, pc, usageOf } from "../account/meta";
import { PanelGroup } from "../account/PanelGroup";
import { Group } from "../Group";
import { PromptCacheSessionsGroup } from "../spend/PromptCacheSessions";

let providerList: Promise<ProviderInfo[]> | null = null;
/** `list_providers`, asked once for the window's lifetime. */
function useProviders(): ProviderInfo[] {
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  useEffect(() => {
    providerList ??= invoke<ProviderInfo[]>("list_providers");
    let live = true;
    providerList.then((p) => { if (live) setProviders(p); }).catch(() => { providerList = null; });
    return () => { live = false; };
  }, []);
  return providers;
}

/** One account: whether it is on the panel, where its figures come from, what it currently reads. */
export function AccountPane({ id, settings, onNavigate }: {
  id: string;
  settings: AppSettings;
  /** Called with a pane id, e.g. "appearance" once the account being shown has been removed. */
  onNavigate?: (pane: string) => void;
}) {
  const { provider, primary } = accountParts(id, settings);
  const providers = useProviders();
  const { usages, refreshing } = useUsage();
  const usage = usageOf(usages, id);
  const enabled = settings.enabledAccounts.includes(id);
  const meta = metaOf(provider);
  const multipleAccounts = providers.find((p) => p.id === provider)?.multipleAccounts ?? false;
  // Nothing chosen yet (upstream `needsProviderSelection`): no rail, no fetching, nothing to connect.
  const needsProviderSelection = settings.enabledAccounts.length === 0;

  // An added account that has just been removed: the shell is about to move to another pane.
  if (!primary && !settings.extraAccounts.some((a) => a.id === id)) return null;

  return (
    <div className="pane-stack">
      {/* What switching it on will do is exactly what somebody should read first. */}
      {!enabled && primary && meta.access && <p className="note">{pc(meta.access)}</p>}

      {provider === "extension" && <p className="note">{t("Only enable trusted Windows .exe programs. They run with your permissions.")}</p>}
      <PanelGroup id={id} provider={provider} primary={primary} settings={settings} usage={usage} />

      {!needsProviderSelection && (
        <>
          {enabled && <LiveUsageGroup id={id} settings={settings} usage={usage} refreshing={refreshing.includes(id)} />}
          {enabled && usage && usage.windows.length > 0 && <AccountQuotaCurve usage={usage} settings={settings} />}
          {settings.detailedCards.includes(id) && <CardContents id={id} provider={provider} settings={settings} />}
          {!!usage?.metrics?.length && <Group title={t("Metrics")}><ExtensionMetrics metrics={usage.metrics} /></Group>}
          {provider === "extension" && usage?.creditRemaining && usage.windows.every(w => w.kind.type === "balance") &&
            <Group title={t("Credit balance")}>
              <BalanceBasisRow id={id} settings={settings} />
              {settings.balanceBases[id] === "budget" && <BalanceBudgetRow id={id} settings={settings} />}
            </Group>}
          <ConnectionGroup id={id} provider={provider} primary={primary} settings={settings} usage={usage} />
        </>
      )}
      {(!needsProviderSelection || provider === "magpie") && (
        <AccountsGroup
          id={id}
          provider={provider}
          primary={primary}
          settings={settings}
          multipleAccounts={multipleAccounts}
          onNavigate={(pane) => onNavigate?.(pane)}
        />
      )}
      {!needsProviderSelection && (
        <DiagnosticsGroup id={id} provider={provider} primary={primary} settings={settings} usage={usage} refreshing={refreshing.includes(id)} />
      )}

      {enabled && <ServiceStatusGroup id={id} provider={provider} settings={settings} />}
      <WindowStarterGroup id={id} provider={provider} settings={settings} />

      {/* Its own group rather than a row under Connection, which is about credentials and routes. This is a
          notification, and the figure is per account: the providers that report a balance do not price in the same
          currency. */}
      {((primary && meta.reportsBalance) || (provider === "extension" && usage?.creditRemaining)) && (
        <Group title={t("Notifications")}>
          <LowBalanceRow id={id} settings={settings} />
        </Group>
      )}

      <OpenCodeConsoleGroup id={id} provider={provider} settings={settings} />
      <DeepSeekConsoleGroup id={id} provider={provider} settings={settings} />

      {/* Live, so ahead of the history: which conversations still hold a prompt cache, and for how long. */}
      {primary && provider === "claudeCode" && settings.readsTokenSpend && enabled && (
        <PromptCacheSessionsGroup provider={provider} />
      )}

      {/* The estimate is money, and money needs the token split only a transcript carries. */}
      {primary && (meta.keepsLocalTranscripts || provider === "antigravity") && (
        <EstimatedValueGroup id={id} usage={usage} readsTokenSpend={settings.readsTokenSpend} />
      )}

      {provider === "qoder" && enabled && <QoderCredits key={settings.sources[id] ?? "international"} />}
      {primary && <AccountHistoryGroup id={id} provider={provider} settings={settings} />}

      {provider === "antigravity" && settings.readsTokenSpend && <AntigravityFolders />}
    </div>
  );
}
