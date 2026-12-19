// Ported from upstream Settings/AccountConnectionGroup.swift: where a provider's figures come from, plus anything
// that route needs setting up.
//
// Not drawn when it would be empty. An added account of a provider with one route has nothing here, and a
// "Connection" heading over an empty box reads as a control that failed to load.
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { t } from "../../shared/i18n";
import type { ProviderUsage } from "../../shared/model";
import type { AppSettings } from "../../shared/settings";
import { Button, Select } from "../controls";
import { Group, Row } from "../Group";
import { BalanceBasisRow, BalanceBudgetRow, ServerAddressRow } from "./ConnectionRows";
import { hasConnectionControls, metaOf, pc, type CredentialKind, type UsageSourceId } from "./meta";
import { CopilotSignInRows } from "./SignIn";
import { StatusLineRow } from "./StatusLineRow";
import { setSource } from "./store";

const sourceTitle: Record<UsageSourceId, string> = {
  automatic: "Automatic",
  endpoint: "Usage endpoint",
  tooling: "Provider tooling",
  desktopApp: "Desktop app",
  browserSession: "Browser session",
  apiKey: "API key",
};

/** What a route actually is, which differs per provider (upstream `UsageSource.detail(for:)`). */
function sourceDetail(source: UsageSourceId, provider: string): string {
  if (provider === "deepSeek" || provider === "openCodeGo") {
    if (source === "apiKey") return provider === "deepSeek" ? t("Uses only the key you entered.") : t("Uses the key you entered, or the one OpenCode saved.");
    if (source === "browserSession") return t("Uses your console sign-in in Pulse.");
    return t("Uses the key when it answers, else the console session.");
  }
  if (source === "browserSession") return t("Uses a browser session you import in Settings.");
  if (provider === "workBuddy") return source === "desktopApp"
    ? t("Asks only the WorkBuddy app, with its own sign-in, while it is open.")
    : t("Asks the WorkBuddy app while it is open, else uses the browser session.");
  if (provider === "openDesign") return source === "desktopApp"
    ? t("Uses the login Open Design saved in ~/.amr.")
    : t("Uses the browser session, else the login the Open Design app saved.");
  if (provider === "antigravity") {
    if (source === "desktopApp") return t("Only while Antigravity is open.");
    if (source === "tooling") return t("Uses the account signed in to agy CLI.");
    return t("Checks the desktop app first, then reads /usage from agy CLI.");
  }
  if (source === "automatic") return t("Use the endpoint when possible, the other route when not.");
  if (source === "endpoint") {
    return provider === "claudeCode"
      ? t("Reads your account's limits with the login Claude Code saved.")
      : t("Reads your account's limits with the login Codex saved.");
  }
  return provider === "claudeCode"
    ? t("Uses whatever Claude Code last reported to its status line.")
    : t("Asks the Codex app server, which signs in on its own.");
}

export function ConnectionGroup({ id, provider, primary, settings, usage }: {
  id: string;
  provider: string;
  primary: boolean;
  settings: AppSettings;
  usage: ProviderUsage | undefined;
}) {
  if (!hasConnectionControls(provider, primary)) return null;
  const meta = metaOf(provider);
  const sites = provider === "minimax" ? ["minimax.io", "minimaxi.com"] : provider === "qoder" ? ["qoder.com", "qoder.com.cn"] : null;
  const site = sites ? (settings.sources[id] === "china" ? "china" : "international") : null;
  const agy = provider === "antigravity";
  const route = meta.soleRoute?.name ?? (meta.credential ? credentialTitle(meta.credential) : "GitHub account");
  const choices = meta.sourceChoice ?? [];
  const shownSource = choices.find((key) => key === settings.sources[id]) ?? "automatic";

  return (
    <div id="connection">
      <Group title={t("Connection")}>
        {/* A provider with a single route gets told, not asked: a picker with one entry cannot do anything. */}
        {meta.sourceChoice ? (
          <Row title={t("Read usage from")} subtitle={sourceDetail(shownSource, provider)}>
            <Select<UsageSourceId>
              label={t("Read usage from")}
              value={shownSource}
              options={choices.map((s) => ({ value: s, label: agy && s === "tooling" ? "agy CLI" : t(sourceTitle[s]) }))}
              onChange={(s) => void setSource(settings, id, s)}
            />
          </Row>
        ) : (
          <Row title={t("Read usage from")} subtitle={meta.soleRoute ? t(meta.soleRoute.note) : undefined} wrap>
            <span className="value-text route-name">
              {t(route)}
            </span>
          </Row>
        )}
        {meta.githubSignIn && <CopilotSignInRows id={id} />}

        {/* Above the key, because it is asked first: nothing can be sent anywhere until Pulse knows where. */}
        {meta.serverAddress && <ServerAddressRow id={id} settings={settings} />}

        {sites && site && (
          <Row title={t("Site")} subtitle={provider === "minimax" ? t("Where your key is from. Each site has its own.") : t("Where you signed in. Each site keeps its own session.")}>
            <Select label={t("Site")} value={site}
              options={[{ value: "international", label: sites[0] }, { value: "china", label: sites[1] }]}
              onChange={value => void setSource(settings, id, value === "china" ? value : "automatic")} />
          </Row>
        )}

        {meta.credential && (
          <CredentialRow key={site} site={site} id={id} provider={provider} kind={meta.credential} />
        )}

        {/* Every API account that reports money: the ring has no denominator until one of three is chosen. */}
        {meta.balanceRing && hasBalanceRing(usage) && (
          <>
            <BalanceBasisRow id={id} settings={settings} />
            {(settings.balanceBases[id] ?? "sinceTopUp") === "budget" && <BalanceBudgetRow id={id} settings={settings} />}
          </>
        )}

        {/* The status line has to be registered before it can report anything, so the control for that follows the
            choice that needs it. */}
        {provider === "claudeCode" && shownSource !== "endpoint" && <StatusLineRow />}
      </Group>
    </div>
  );
}

/** An API account whose reading is money, not limits of its own (upstream `AccountEntryFields.hasBalanceRing`). */
function hasBalanceRing(usage: ProviderUsage | undefined): boolean {
  return (usage?.windows ?? []).every((w) => w.estimate === "sinceTopUp" || w.estimate === "yourBudget");
}

function credentialTitle(kind: CredentialKind): string {
  switch (kind) {
    case "sessionCookie": return t("Session cookie");
    case "browserSession": return t("Browser session");
    default: return t("API key");
  }
}

function keySubtitle(provider: string, site: string | null): string {
  if (provider === "minimax" && site === "china") return pc("From platform.minimaxi.com. Stored encrypted on this Mac.");
  return pc(metaOf(provider).keySubtitle ?? "Stored encrypted on this Mac.");
}

/** The credential field: a password box with Show, Save and Remove. Only whether a key exists is ever read back. */
function CredentialRow({ id, provider, kind, site }: { id: string; provider: string; kind: CredentialKind; site: string | null }) {
  const [saved, setSaved] = useState(false);
  const [draft, setDraft] = useState("");
  const [revealed, setRevealed] = useState(false);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    setDraft("");
    setRevealed(false);
    invoke<boolean>("has_secret", { id }).then(setSaved).catch(() => {});
  }, [id]);

  const save = async () => {
    if (!draft.trim()) return;
    try {
      await invoke("set_secret", { id, site, value: draft.trim() });
      setDraft("");
      setSaved(true);
      setFailed(false);
    } catch { setFailed(true); }
  };
  const remove = async () => {
    try {
      await invoke("set_secret", { id, site, value: null });
      setSaved(false);
      setFailed(false);
    } catch { setFailed(true); }
  };

  const title = credentialTitle(kind);
  return (
    <Row title={title} subtitle={failed ? t("Could not save credential") : saved ? `${t("Saved")}. ${keySubtitle(provider, site)}` : keySubtitle(provider, site)} invalid={failed} wrap>
      <input
        id="account-credential"
        className="text-field"
        type={revealed ? "text" : "password"}
        aria-label={title}
        value={draft}
        placeholder={saved ? "••••••••••••" : ""}
        spellCheck={false}
        autoComplete="off"
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => { if (e.key === "Enter") void save(); }}
      />
      <Button onClick={() => setRevealed((r) => !r)}>{revealed ? t("Hide") : t("Show")}</Button>
      <Button disabled={!draft.trim()} onClick={() => void save()}>{t("Save")}</Button>
      <Button disabled={!saved} onClick={() => void remove()}>{t("Remove")}</Button>
    </Row>
  );
}
