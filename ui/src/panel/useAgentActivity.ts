import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";

export interface AgentActivitySnapshot {
  busy: string[];
  lastStep: { at: string; tokensPerSecond: number } | null;
}

export function useAgentActivity(): AgentActivitySnapshot {
  const [snapshot, setSnapshot] = useState<AgentActivitySnapshot>({ busy: [], lastStep: null });
  useEffect(() => {
    let live = true;
    const subscription = listen<AgentActivitySnapshot>("agent-activity", ({ payload }) => {
      if (!live) return;
      setSnapshot((previous) => {
        const sameProviders = previous.busy.length === payload.busy.length
          && previous.busy.every((id, index) => id === payload.busy[index]);
        const sameStep = previous.lastStep?.at === payload.lastStep?.at
          && previous.lastStep?.tokensPerSecond === payload.lastStep?.tokensPerSecond;
        return sameProviders && sameStep ? previous : payload;
      });
    });
    void subscription.catch(() => {});
    return () => {
      live = false;
      void subscription.then((unlisten) => unlisten(), () => {});
    };
  }, []);
  return snapshot;
}
