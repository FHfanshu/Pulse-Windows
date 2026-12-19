import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { t } from "../../shared/i18n";
import { Button } from "../controls";
import { Group, Row } from "../Group";

function message(error: unknown) {
  switch (String(error)) {
    case "noProfiles":
      return t("No conversations folder found. Choose a folder with local Antigravity sessions.");
    case "duplicateFolder":
      return t("This folder is already on the list.");
    default:
      return t("Pulse couldn’t read or save the folder list.");
  }
}

function displayPath(path: string) {
  return path.replace(/^\\\\\?\\UNC\\/i, "\\\\").replace(/^\\\\\?\\(?=[A-Z]:)/i, "");
}

export function AntigravityFolders() {
  const [folders, setFolders] = useState<string[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(true);

  useEffect(() => {
    let live = true;
    invoke<string[]>("antigravity_folders_list")
      .then((paths) => { if (live) setFolders(paths ?? []); })
      .catch((failure) => { if (live) setError(message(failure)); })
      .finally(() => { if (live) setBusy(false); });
    return () => { live = false; };
  }, []);

  const change = async (path?: string) => {
    setBusy(true);
    setError("");
    try {
      const paths = path === undefined
        ? await invoke<string[] | null>("antigravity_folders_add", { title: t("Add Folder…") })
        : await invoke<string[]>("antigravity_folders_remove", { path });
      if (paths !== null) setFolders(paths);
    } catch (failure) {
      setError(message(failure));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Group title={t("Antigravity ACP folders")}>
      <div role="status" className={error ? "row row-subtitle error" : undefined}>{error}</div>
      <Row
        title={t("Add missing sessions here. ACP usage counts toward Antigravity CLI.")}
        subtitle={t("Choose a conversations folder, its parent, or a folder containing separate chats. For Paperclip, choose acpx.")}
        wrap
      >
        <Button disabled={busy} onClick={() => void change()}>{t("Add Folder…")}</Button>
      </Row>
      {folders.map((path) => (
        <Row key={path} title={displayPath(path)} wrap>
          <Button disabled={busy} label={t("Remove %@", displayPath(path))} onClick={() => void change(path)}>
            {t("Remove")}
          </Button>
        </Row>
      ))}
    </Group>
  );
}
