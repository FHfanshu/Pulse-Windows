import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { t } from "../../shared/i18n";
import type { AppSettings } from "../../shared/settings";
import { Button, TextField } from "../controls";
import { Group, Row } from "../Group";
import { renameAccount } from "./store";

function failureMessage(error: unknown): string {
  const reason = String(error).replace(/^Error:\s*/, "");
  switch (reason) {
    case "invalidAddress": return t("Enter a valid remote gateway address.");
    case "invalidKey": return t("Enter the gateway key.");
    case "duplicateAddress": return t("This remote gateway is already added.");
    case "saveFailed": return t("Pulse could not save this remote gateway.");
    default: return t("Pulse could not add this remote gateway.");
  }
}

export function MagpieAccounts({ id, primary, settings, onNavigate }: {
  id: string;
  primary: boolean;
  settings: AppSettings;
  onNavigate: (pane: string) => void;
}) {
  const extra = settings.extraAccounts.find((a) => a.id === id);
  const address = settings.serverAddresses[id] ?? "";
  const [name, setName] = useState("");
  const [remoteAddress, setRemoteAddress] = useState("");
  const [key, setKey] = useState("");
  const [error, setError] = useState("");

  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);

  const save = async () => {
    setBusy(true);
    setError("");
    try {
      if (primary) {
        const newId = await invoke<string>("magpie_add", { name: name.trim(), address: remoteAddress.trim(), key: key.trim() });
        setKey("");
        onNavigate(`account:${newId}`);
      } else {
        await invoke("magpie_remove", { id });
        onNavigate("account:magpie");
      }
    } catch (e) {
      setError(primary ? failureMessage(e) : t("Pulse could not remove this remote gateway."));
    } finally {
      setBusy(false);
    }
  };

  if (!primary) {
    if (!extra) return null;
    return (
      <Group title={t("Remote Magpie")}>
        <Row title={t("Name")}>
          <TextField label={t("Name")} value={extra.name} onCommit={(v) => {
            if (v.trim() && v.trim() !== extra.name) void renameAccount(settings, id, v.trim());
          }} />
        </Row>
        <Row title={t("Address")}>
          <span className="value-text selectable" style={{ overflowWrap: "anywhere" }}>{address}</span>
        </Row>
        <Row title={t("Remove gateway")} subtitle={error || t("Removes the saved key and quota readings from this PC.")} invalid={!!error}>
          <Button disabled={busy} onClick={() => void save()}>{t("Remove")}</Button>
        </Row>
      </Group>
    );
  }

  return (
    <Group title={t("Remote Magpie")}>
      {!editing ? (
        <Row title={t("Add remote gateway")}>
          <Button onClick={() => setEditing(true)}>{t("Add…")}</Button>
        </Row>
      ) : (
        <>
          <Row title={t("Name")}>
            <TextField label={t("Name")} value={name} onDraft={setName} onCommit={setName} />
          </Row>
          <Row title={t("Address")}>
            <TextField label={t("Address")} value={remoteAddress} placeholder="192.168.1.20:3425" onDraft={setRemoteAddress} onCommit={setRemoteAddress} />
          </Row>
          <Row title={t("Gateway key")} subtitle={t("Quota access required. Encrypted on this PC.")}>
            <TextField type="password" label={t("Gateway key")} value={key} onDraft={setKey} onCommit={setKey} />
          </Row>
          <Row title={t("Add remote gateway")} subtitle={error || null} invalid={!!error}>
            <Button disabled={busy} onClick={() => {
              setName(""); setRemoteAddress(""); setKey(""); setError(""); setEditing(false);
            }}>{t("Cancel")}</Button>
            <Button onClick={() => void save()} disabled={busy || !name.trim() || !remoteAddress.trim() || !key.trim()}>{t("Save")}</Button>
          </Row>
        </>
      )}
    </Group>
  );
}
