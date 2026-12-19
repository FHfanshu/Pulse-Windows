import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { t } from "../../shared/i18n";
import { updateSettings, type AppSettings, type RefreshInterval } from "../../shared/settings";
import { Segmented, Select, TextField } from "../controls";
import { Group, Row } from "../Group";

const fixedMinutes = [2, 5, 10, 15, 30];
type ProxyMode = NonNullable<AppSettings["networkProxy"]["mode"]>;

/** Refresh cadence and the optional proxy. */
export function NetworkPane({ settings }: { settings: AppSettings }) {
  const interval = settings.refreshInterval;
  const intervalValue = interval.type === "fixed" ? interval.minutes : 0;
  const intervalOptions = [
    { value: 0, label: t("Automatic") },
    ...fixedMinutes.map((m) => ({ value: m, label: t("%@ minutes", m) })),
  ];
  const setInterval = (value: number) => {
    const refreshInterval: RefreshInterval = value === 0 ? { type: "adaptive" } : { type: "fixed", minutes: value };
    updateSettings({ refreshInterval });
  };

  return (
    <div className="pane-stack">
      <Group title={t("Refresh")}>
        <Row title={t("Check every")} subtitle={t("How often to fetch new figures.")}>
          <Select label={t("Check every")} value={intervalValue} options={intervalOptions} onChange={setInterval} />
        </Row>
      </Group>
      <Group title={t("Network")}>
        <ProxyRows settings={settings} />
      </Group>
    </div>
  );
}

/** Host and port are saved together, and only when both are valid; invalid text stays and says why. */
function ProxyRows({ settings }: { settings: AppSettings }) {
  const proxy = settings.networkProxy;
  const mode: ProxyMode = proxy.mode || (proxy.enabled ? "manual" : "system");
  const [host, setHost] = useState(proxy.host);
  const [port, setPort] = useState(proxy.port ? String(proxy.port) : "");
  const [hostInvalid, setHostInvalid] = useState(false);
  const [portInvalid, setPortInvalid] = useState(false);
  const [systemAvailable, setSystemAvailable] = useState<boolean>();
  const scheme = proxy.scheme === "socks5" ? "socks5" : "http";

  useEffect(() => { setHost(proxy.host); }, [proxy.host]);
  useEffect(() => { setPort(proxy.port ? String(proxy.port) : ""); }, [proxy.port]);
  useEffect(() => {
    if (mode !== "requireSystem") return;
    let active = true;
    const check = () => {
      void invoke<boolean>("network_proxy_available").then((available) => {
        if (active) setSystemAvailable(available);
      }).catch(() => {});
    };
    setSystemAvailable(undefined);
    check();
    const timer = window.setInterval(check, 3000);
    return () => { active = false; window.clearInterval(timer); };
  }, [mode]);

  const descriptions: Record<ProxyMode, string> = {
    direct: t("Pulse connects directly and ignores Windows and environment proxy settings."),
    system: t("Uses the Windows or environment proxy when available, or connects directly."),
    requireSystem: systemAvailable === false
      ? t("No system proxy is configured, so Pulse is holding back external requests.")
      : t("Uses the system proxy and holds back external requests when none applies."),
    manual: t("A proxy for Pulse only."),
  };

  const save = (nextHost: string, nextPort: string) => {
    const cleanHost = nextHost.trim();
    const portNumber = /^\d+$/.test(nextPort.trim()) ? Number(nextPort.trim()) : NaN;
    const validPort = portNumber >= 1 && portNumber <= 65535;
    const validHost = validProxyHost(cleanHost);
    setHostInvalid(!validHost);
    setPortInvalid(!validPort);
    if (!validHost || !validPort) return;
    setHost(cleanHost);
    setPort(String(portNumber));
    void updateSettings({ networkProxy: { mode: "manual", enabled: true, scheme, host: cleanHost, port: portNumber } });
  };

  const chooseMode = (next: ProxyMode) => {
    setHostInvalid(false);
    setPortInvalid(false);
    void updateSettings({ networkProxy: { ...proxy, mode: next, enabled: next === "manual" } });
  };

  return (
    <>
      <Row title={t("Proxy")} subtitle={descriptions[mode]} wrap>
        <Select<ProxyMode>
          label={t("Proxy")}
          value={mode}
          options={[
            { value: "direct", label: t("No Proxy") }, { value: "system", label: t("Follow System") },
            { value: "requireSystem", label: t("System Proxy Only") }, { value: "manual", label: t("Custom Proxy") },
          ]}
          onChange={chooseMode}
        />
      </Row>
      {mode === "manual" && (
        <>
          <Row title={t("Type")}>
            <Segmented
              label={t("Type")}
              value={scheme}
              options={[{ value: "http", label: t("HTTP") }, { value: "socks5", label: t("SOCKS5") }]}
              onChange={(next) => void updateSettings({ networkProxy: { ...proxy, scheme: next } })}
            />
          </Row>
          <Row
            title={t("Host")}
            subtitle={hostInvalid ? t("Enter a valid proxy host.") : t("The proxy server's name or address.")}
            invalid={hostInvalid}
          >
            <TextField label={t("Host")} value={host} placeholder="127.0.0.1" onDraft={setHost} onCommit={(v) => save(v, port)} />
          </Row>
          <Row
            title={t("Port")}
            subtitle={portInvalid ? t("Enter a whole number from 1 to 65535.") : t("A number from 1 to 65535.")}
            invalid={portInvalid}
          >
            <TextField label={t("Port")} value={port} placeholder="7897" onDraft={setPort} onCommit={(v) => save(host, v)} />
          </Row>
        </>
      )}
    </>
  );
}

function validProxyHost(host: string) {
  if (!host || /[\s/\\@?#%]/.test(host)) return false;
  const address = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  try {
    return Boolean(new URL(`http://${address}:7897`).hostname);
  } catch {
    return false;
  }
}
