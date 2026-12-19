// The shareable diagnostic is a fixed list of metadata. Reply previews stay local.
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { unavailableMessage } from "../../shared/copy";
import { t } from "../../shared/i18n";
import type { ProviderUsage } from "../../shared/model";
import type { AppSettings } from "../../shared/settings";
import { intlLocale } from "../../shared/spend";
import { Button } from "../controls";
import { Group, Row } from "../Group";
import { helpUrl, remedyFor, type Remedy } from "./meta";

/** When each account's last pass finished, as this window saw it. Outlives the pane, not the window. */
const checkedAt = new Map<string, number>();

function useCheckedAt(id: string, refreshing: boolean, usage: ProviderUsage | undefined): number | null {
  const was = useRef(refreshing);
  useEffect(() => {
    if (was.current && !refreshing) checkedAt.set(id, Date.now());
    was.current = refreshing;
  }, [id, refreshing]);
  const seen = checkedAt.get(id);
  if (seen != null) return seen;
  // A live reading came out of a check that succeeded, and is the best account of when.
  return usage?.state.kind === "live" && usage.observedAt ? Date.parse(usage.observedAt) : null;
}

const originTitle = (usage: ProviderUsage): string | null => {
  switch (usage.origin) {
    case "extension": return t("Extension program");
    case "magpieGateway": return t("Magpie gateway");
    case "magpieRemote": return t("Remote Magpie");
    case "antigravityCli": return "agy CLI";
    case "endpoint":
    case "apiKey": return t("Usage endpoint");
    case "statusLine": return t("Claude Code status line");
    case "localLogin":
    case "localStore": return t("The app's saved plan");
    case "browserSession": return t("Signed-in web page");
    case "helper":
      return { codex: t("Codex app server"), kiro: t("Kiro CLI ACP"), antigravity: t("Local language server") }[usage.account.provider] ?? t("Provider tooling");
    default: return null;
  }
};

const stamp = (ms: number | null) =>
  ms == null
    ? t("Not recorded")
    : new Intl.DateTimeFormat(intlLocale(), { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" }).format(ms);

/** Upstream `ConnectionDiagnostic.message`. */
function stateMessage(usage: ProviderUsage): string {
  switch (usage.state.kind) {
    case "live": return t("Reading received");
    case "stale": return t("Older reading received");
    case "unavailable": return unavailableMessage(usage.state.reason);
  }
}

/** Upstream `ConnectionDiagnostic.report`: only source, status and timestamps; no account details or secrets. */
async function report(provider: string, primary: boolean, preference: string, usage: ProviderUsage, checked: number | null): Promise<string> {
  const iso = (ms: number | null | string) => (ms == null ? "unknown" : new Date(ms).toISOString());
  const token = usage.state.kind === "unavailable" ? usage.state.reason : usage.state.kind;
  let version = "development";
  try {
    version = await getVersion();
  } catch { /* running outside the app */ }
  return [
    "Pulse connection diagnostic (v1)",
    `version: ${version}`,
    `generatedAt: ${iso(Date.now())}`,
    `provider: ${provider}`,
    `accountType: ${primary ? "primary" : "added"}`,
    `preference: ${provider === "magpie" ? (primary ? "local" : "remote") : primary ? preference : "endpoint"}`,
    `checkedAt: ${iso(checked)}`,
    `checkResult: ${checked == null ? "notChecked" : token}`,
    `displayState: ${token}`,
    `displayOrigin: ${usage.origin ?? "unknown"}`,
    `displayUsesCache: ${usage.isCached}`,
    `observedAt: ${iso(usage.observedAt ? Date.parse(usage.observedAt) : null)}`,
    `lastSuccessfulReadingAt: ${iso(usage.observedAt ? Date.parse(usage.observedAt) : null)}`,
  ].join("\n");
}

const remedyTitle = (r: Remedy): string => {
  switch (r.type) {
    case "signIn": return t("Sign in again…");
    case "editCredential": return t("Edit credential");
    case "editAddress": return t("Edit address");
    case "readBrowser": return t("Read from browser");
    case "connectStatusLine": return t("Connect status line");
    case "openApp": return t("Open %@", r.name);
    case "copyCommand": return t("Copy login command");
    case "retry": return t("Retry");
    case "help": return t("Setup help");
  }
};

/** Brings the reader to a field further down the connection card and puts the cursor there. */
function focusField(field: string) {
  document.getElementById("connection")?.scrollIntoView({ behavior: "smooth", block: "start" });
  window.setTimeout(() => document.getElementById(field)?.focus(), 250);
}

export function DiagnosticsGroup({ id, provider, primary, settings, usage, refreshing }: {
  id: string;
  provider: string;
  primary: boolean;
  settings: AppSettings;
  usage: ProviderUsage | undefined;
  /** This account is being asked right now. */
  refreshing: boolean;
}) {
  const checked = useCheckedAt(id, refreshing, usage);
  const [copied, setCopied] = useState(false);
  const [repairMessage, setRepairMessage] = useState<string | null>(null);
  useEffect(() => { setRepairMessage(null); setCopied(false); }, [id]);

  const reason = usage?.state.kind === "unavailable" ? usage.state.reason : null;
  const remedy = reason ? remedyFor(reason, primary, provider) : null;

  const repair = async (r: Remedy) => {
    setRepairMessage(null);
    switch (r.type) {
      case "editCredential": return focusField("account-credential");
      case "editAddress": return focusField("account-address");
      case "readBrowser": return document.getElementById("console-sign-in")?.scrollIntoView({ behavior: "smooth", block: "center" });
      case "connectStatusLine": {
        const ok = await invoke<boolean>("set_status_line", { connected: true }).catch(() => false);
        setRepairMessage(ok ? t("Connected. Use Claude Code to send a new reading.") : t("Couldn't connect the status line. Open setup help."));
        void invoke("refresh", { account: id });
        return;
      }
      case "copyCommand":
        await navigator.clipboard.writeText(r.command).catch(() => {});
        setRepairMessage(t("Copied — run %@ in your terminal, then retry.", r.command));
        return;
      case "retry": return void invoke("refresh", { account: id });
      case "help": return void invoke("open_external", { url: helpUrl(provider) });
      // An added account signs in again through Pulse's own flow; the primary one belongs to its CLI.
      case "signIn":
        if (!primary) void invoke("signin_start", { provider, replacing: id });
        return;
      // Launching another program (openApp) has no Windows equivalent yet.
      default: return;
    }
  };
  const unsupported = remedy && ((remedy.type === "signIn" && primary) || remedy.type === "openApp");
  const [expanded, setExpanded] = useState(false);
  const [responses, setResponses] = useState<{ endpoint: string; status: number | null; body: string }[]>([]);
  useEffect(() => {
    let active = true;
    setResponses([]);
    setCopied(false);
    if (expanded && !refreshing && usage && settings.enabledAccounts.includes(id)) {
      void invoke<typeof responses>("server_replies", { id }).then(data => { if (active) setResponses(data ?? []); }).catch(() => {});
    }
    return () => { active = false; };
  }, [expanded, refreshing, id, checked, usage?.observedAt, reason, settings.enabledAccounts]);

  return (
    <>
    {reason && remedy && settings.enabledAccounts.includes(id) && (
      <Group>
        <Row title={t("Next step")} subtitle={repairMessage ?? unavailableMessage(reason)}>
          {unsupported
            ? <Button onClick={() => void repair({ type: "help" })}>{t("Setup help")}</Button>
            : <Button disabled={refreshing} onClick={() => void repair(remedy)}>{remedyTitle(remedy)}</Button>}
        </Row>
      </Group>
    )}
    <details className="disclosure diagnostics" onToggle={event => setExpanded(event.currentTarget.open)}>
      <summary>{t("Connection diagnostics")} · {usage ? stateMessage(usage) : t("Not yet")}</summary>
      <Group>
      <Row title={t("Checked at")}><span className="value-text small-text selectable">{stamp(checked)}</span></Row>
      <Row title={t("Last successful reading")}>
        <span className="value-text small-text selectable">{stamp(usage?.observedAt ? Date.parse(usage.observedAt) : null)}</span>
      </Row>
      <Row
        title={t("Displayed figures")}
        subtitle={usage?.isCached ? t("Showing a saved reading; its original source is retained.") : null}
      >
        <span className="value-text small-text">{(usage && originTitle(usage)) ?? t("Source not recorded")}</span>
      </Row>
      {!!responses.length && (
        <details className="reply-list">
          <summary>{t("Server replies")}</summary>
          <p className="note">{t("Credentials are hidden. A reply can show an email or balance, so it stays out of shared diagnostics.")}</p>
          {responses.map(({ endpoint, status, body }, index) => (
            <div key={index}>
              <div className="row-title selectable">{endpoint} · {status ?? t("No reply")}</div>
              {body && <pre className="selectable">{body}</pre>}
            </div>
          ))}
        </details>
      )}
      <Row title={t("Share diagnostics")} subtitle={t("Only source, status and timestamps; no account details or secrets.")}>
        <Button
          disabled={!usage}
          onClick={() => {
            if (!usage) return;
            void report(provider, primary, settings.sources[id] ?? "automatic", usage, checked).then((text) =>
              navigator.clipboard.writeText(text).then(() => setCopied(true)).catch(() => setCopied(false)),
            );
          }}
        >
          {copied ? t("Copied") : t("Copy diagnostics")}
        </Button>
      </Row>
      <Row title={t("Setup help")}>
        <Button onClick={() => void invoke("open_external", { url: helpUrl(provider) })}>{t("Open")}</Button>
      </Row>
      </Group>
    </details>
    </>
  );
}
