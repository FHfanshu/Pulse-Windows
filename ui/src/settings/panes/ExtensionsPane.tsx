import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useState } from "react";
import { ProviderIcon } from "../../panel/Icon";
import { t } from "../../shared/i18n";
import type { AppSettings } from "../../shared/settings";
import { Button } from "../controls";
import { Group, Row } from "../Group";
import { accountPaneId } from "../panes";

type Item = { id: string; folder: string; name: string; program: string; error: string | null };

export function ExtensionsPane({ settings, onSelect }: { settings: AppSettings; onSelect: (id: string) => void }) {
  const [items, setItems] = useState<Item[]>([]);
  const [busy, setBusy] = useState(true);
  const [failed, setFailed] = useState(false);
  const scan = useCallback(async () => {
    setBusy(true);
    setFailed(false);
    try { setItems(await invoke<Item[]>("scan_extensions") ?? []); }
    catch { setFailed(true); }
    finally { setBusy(false); }
  }, []);
  useEffect(() => { void scan(); }, [scan]);

  return (
    <div className="pane-stack">
      <p className="note">{t("An extension is a program you add that reports one account's usage. Pulse draws its output as a ring, runs it only once you switch it on, and gives it no credentials.")}</p>
      <Group title={t("Extensions folder")}>
        <Row title={t("Each extension is a folder of its own, holding pulse-extension.json and its program.")}
          subtitle={t("Only enable trusted Windows .exe programs. They run with your permissions.")} wrap>
          <Button onClick={() => void invoke("open_extensions_folder").catch(() => setFailed(true))}>{t("Show in Finder")}</Button>
          <Button onClick={() => void scan()} disabled={busy}>{t("Look again")}</Button>
        </Row>
        {failed && <Row title={t("Could not open the extensions folder.")} invalid />}
      </Group>
      <Group title={t("Extensions")}>
        {!items.length && <Row title={busy ? t("Checking…") : t("None yet")} />}
        {items.map(item => item.error
          ? <Row key={item.folder} title={item.folder} subtitle={t(item.error, item.id.slice(10))} invalid />
          : <Row key={item.folder} title={item.name} icon={<ProviderIcon provider={item.id} size={20} />}
              subtitle={item.folder + " / " + item.program} wrap>
              {settings.enabledAccounts.includes(item.id) && <span className="value-text">{t("Shown in the panel")}</span>}
              <Button label={t("Open %@", item.name)} onClick={() => onSelect(accountPaneId(item.id))}>{t("Open")}</Button>
            </Row>)}
      </Group>
      <p className="note">{t("Pulse reads this folder when it starts. After adding or changing an extension, look again.")}</p>
    </div>
  );
}
