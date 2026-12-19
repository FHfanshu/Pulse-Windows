// Provider marks drawn as templates (currentColor), like upstream LobeIconView.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { agentIcon } from "../shared/spend";
const raw = import.meta.glob("../../../assets/icons/*.svg", { query: "?raw", import: "default", eager: true }) as Record<string, string>;

const icons: Record<string, string> = {};
for (const [path, svg] of Object.entries(raw)) {
  const name = path.split("/").pop()!.replace(/\.svg$/, "");
  icons[name] = svg
    .replace(/<title>[\s\S]*?<\/title>/, "")
    .replace(/<svg\b([^>]*)>/, (_, attrs: string) =>
      '<svg width="100%" height="100%"' + attrs.replace(/\s(width|height|style)="[^"]*"/g, "") + ">");
}

/** File stem in assets/icons per provider raw value (upstream Provider.iconResource). */
const providerIcons: Record<string, string> = {
  magpie: "magpie",
  claudeCode: "claude", codex: "openai", kiro: "kiro", antigravity: "antigravity", cursor: "cursor",
  openCodeGo: "opencode", kimiCode: "kimi", zai: "zai", minimax: "minimax", copilot: "github", grok: "grok",
  deepSeek: "deepseek", factory: "extension", gemini: "geminicli", augment: "extension", warp: "extension",
  windsurf: "windsurf", moonshot: "moonshot", openAIPlatform: "openai", amp: "amp",
  meshy: "meshy", trustedRouter: "extension", siliconFlow: "siliconcloud", siliconFlowChina: "siliconcloud", tripo: "tripo",
  dimAgent: "dimagent", openDesign: "opendesign", workBuddy: "workbuddy", helmcode: "helmcode",
  qoder: "qoder",
};

export const providerNames: Record<string, string> = {
  magpie: "Magpie",
  claudeCode: "Claude Code", codex: "Codex", kiro: "Kiro", antigravity: "Antigravity", cursor: "Grok Build",
  openCodeGo: "OpenCode Go", kimiCode: "Kimi Code", zai: "Z.ai", minimax: "MiniMax", copilot: "GitHub Copilot",
  grok: "Grok", deepSeek: "DeepSeek", factory: "Factory", gemini: "Gemini CLI", augment: "Augment Code", warp: "Warp",
  windsurf: "Windsurf", moonshot: "Moonshot", openAIPlatform: "OpenAI API", amp: "Amp",
  meshy: "Meshy", trustedRouter: "TrustedRouter", siliconFlow: "SiliconFlow", siliconFlowChina: "SiliconFlow (China)", tripo: "Tripo",
  dimAgent: "DimAgent", openDesign: "Open Design", workBuddy: "WorkBuddy", helmcode: "Helmcode",
  qoder: "Qoder",
};

export function ProviderIcon({ provider, size, opacity = 1 }: { provider: string; size: number; opacity?: number }) {
  if (provider.startsWith("extension#")) return <ExtensionIcon key={provider} id={provider} size={size} opacity={opacity} />;
  return <StemIcon stem={providerIcons[provider] ?? "extension"} size={size} opacity={opacity} />;
}

function ExtensionIcon({ id, size, opacity }: { id: string; size: number; opacity: number }) {
  const [icon, setIcon] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    const read = () => { void invoke<string | null>("extension_icon", { id }).then(src => live && setIcon(src)).catch(() => {}); };
    const un = listen("extensions-changed", read);
    read();
    return () => { live = false; void un.then(off => off()); };
  }, [id]);
  return icon ? <img src={icon} alt="" width={size} height={size} style={{ opacity, objectFit: "contain" }} /> :
    <StemIcon stem="extension" size={size} opacity={opacity} />;
}

/** A spend agent's mark. Where the icon set has none, an empty square of the same size: a borrowed or approximated mark would name the wrong company. */
export function AgentIcon({ agent, size, opacity = 1 }: { agent: string; size: number; opacity?: number }) {
  const stem = agentIcon(agent);
  if (!stem || !icons[stem]) return <span aria-hidden style={{ width: size, height: size, display: "inline-flex" }} />;
  return <StemIcon stem={stem} size={size} opacity={opacity} />;
}

/** A mark by its file stem in assets/icons. */
export function StemIcon({ stem, size, opacity = 1 }: { stem: string; size: number; opacity?: number }) {
  const svg = icons[stem] ?? icons.extension;
  return (
    <span
      aria-hidden
      style={{ width: size, height: size, display: "inline-flex", color: "currentColor", opacity }}
      dangerouslySetInnerHTML={{ __html: svg }}
    />
  );
}
