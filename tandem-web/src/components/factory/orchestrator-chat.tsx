"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  isSdkSessionLive,
  type AgentControlRequest,
  type PermissionDecision,
  type SdkAgentInfo,
  type TranscriptEntry,
  type TranscriptPage,
} from "@/domain/models/factory";

interface OrchestratorChatProps {
  workspaceId: string;
  ideaId: string;
  pollMs?: number;
}

const MAX_SHOWN = 500;
const MAX_BACKOFF_MS = 30_000;

const KIND_LABELS: Record<string, string> = {
  user: "You",
  assistant: "Orchestrator",
  tool: "Tool",
  tool_error: "Tool error",
  permission: "Permission",
  permission_auto: "Permission",
  error: "Error",
  notice: "Notice",
  system: "System",
};

export function OrchestratorChat({ workspaceId, ideaId, pollMs = 2000 }: OrchestratorChatProps) {
  const [entries, setEntries] = useState<TranscriptEntry[]>([]);
  const [agent, setAgent] = useState<SdkAgentInfo | null>(null);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [offline, setOffline] = useState(false);
  const [confirming, setConfirming] = useState<"interrupt" | "stop" | null>(null);
  const logRef = useRef<HTMLDivElement>(null);
  const lastSeq = useRef(0);
  const loading = useRef(false);
  const allowRef = useRef<HTMLButtonElement>(null);
  const base = `/api/workspaces/${encodeURIComponent(workspaceId)}/factory`;

  const load = useCallback(async (): Promise<boolean> => {
    if (loading.current) return true;
    loading.current = true;
    try {
      const res = await fetch(
        `${base}/ideas/${encodeURIComponent(ideaId)}/orchestrator/transcript?since=${lastSeq.current}`,
        { cache: "no-store" }
      );
      if (!res.ok) {
        setOffline(true);
        return false;
      }
      const page = (await res.json()) as TranscriptPage;
      setOffline(false);
      setAgent(page.agent);
      if (page.entries.length > 0) {
        lastSeq.current = page.last_seq;
        setEntries((seen) => [...seen, ...page.entries].slice(-MAX_SHOWN));
      }
      return true;
    } catch {
      setOffline(true);
      return false;
    } finally {
      loading.current = false;
    }
  }, [base, ideaId]);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let delay = pollMs;
    const poll = async () => {
      const ok = await load();
      if (cancelled || pollMs <= 0) return;
      delay = ok ? pollMs : Math.min(delay * 2, MAX_BACKOFF_MS);
      timer = setTimeout(() => void poll(), delay);
    };
    void poll();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [load, pollMs]);

  useEffect(() => {
    const log = logRef.current;
    if (log) log.scrollTop = log.scrollHeight;
  }, [entries]);

  const pending = agent?.pending_permission ?? null;
  const pendingId = pending?.request_id;

  useEffect(() => {
    if (!pendingId) return;
    const active = document.activeElement;
    // Enter on the focused card approves, so never move focus out of a half-typed message.
    if (active instanceof HTMLTextAreaElement && active.value.trim()) return;
    allowRef.current?.focus();
  }, [pendingId]);

  const control = async (request: AgentControlRequest): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      const res = await fetch(
        `${base}/agents/${encodeURIComponent(`orchestrator:${ideaId}`)}/control`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(request),
        }
      );
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        setError(body?.error?.message || `The command failed (${res.status})`);
        return false;
      }
      await load();
      return true;
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : "The command failed");
      return false;
    } finally {
      setBusy(false);
    }
  };

  const decide = (decision: PermissionDecision) => {
    if (pending) void control({ action: "permission", requestId: pending.request_id, decision });
  };

  const send = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!draft.trim()) return;
    if (await control({ action: "message", message: draft })) setDraft("");
  };

  const confirmThen = (action: "interrupt" | "stop") => {
    if (confirming !== action) {
      setConfirming(action);
      return;
    }
    setConfirming(null);
    void control({ action });
  };

  if (!agent && entries.length === 0 && !offline) return null;
  const live = isSdkSessionLive(agent);

  return (
    <section aria-label="Orchestrator chat" className="flex flex-col gap-2 rounded-md border p-3 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-sm font-semibold text-foreground">Orchestrator chat</h3>
        {agent && <Badge variant={live ? "default" : "secondary"}>{agent.state}</Badge>}
        {agent?.cost_usd != null && <span className="font-mono">${agent.cost_usd.toFixed(2)}</span>}
        <Button type="button" variant="ghost" onClick={() => void load()} className="ml-auto min-h-11">
          {offline ? "Retry" : "Refresh"}
        </Button>
      </div>

      {offline && (
        <p role="status" className="text-amber-700 dark:text-amber-300">
          Disconnected from the Orchestrator transcript. Retrying.
        </p>
      )}

      <div
        ref={logRef}
        role="log"
        aria-live="polite"
        tabIndex={0}
        className="flex max-h-96 flex-col gap-2 overflow-y-auto rounded-md bg-muted/20 p-2"
      >
        {entries.length === 0 && <p className="text-muted-foreground">No messages yet.</p>}
        {entries
          .filter((entry) => entry.kind !== "init")
          .map((entry) => (
            <div key={entry.seq}>
              <span className="font-semibold text-muted-foreground">
                {KIND_LABELS[entry.kind] ?? entry.kind}
              </span>
              <p className="whitespace-pre-wrap break-words text-foreground">{entry.detail}</p>
            </div>
          ))}
      </div>

      {agent?.error && <p className="text-destructive">{agent.error}</p>}

      {pending && (
        <div
          role="alertdialog"
          aria-label={`Permission needed for ${pending.tool}`}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              decide("deny");
            }
          }}
          className="flex flex-col gap-2 rounded-md border border-amber-500/60 bg-amber-500/10 p-2"
        >
          <p className="font-semibold text-foreground">Allow {pending.tool}?</p>
          <pre className="max-h-40 overflow-auto whitespace-pre-wrap break-all font-mono">
            {pending.summary}
          </pre>
          <div className="flex flex-wrap gap-2">
            <Button ref={allowRef} type="button" disabled={busy} onClick={() => decide("allow")} className="min-h-11">
              Allow once
            </Button>
            <Button type="button" variant="outline" disabled={busy} onClick={() => decide("always")} className="min-h-11">
              Always for this session
            </Button>
            <Button type="button" variant="destructive" disabled={busy} onClick={() => decide("deny")} className="min-h-11">
              Deny
            </Button>
          </div>
        </div>
      )}

      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}

      {live ? (
        <form onSubmit={(e) => void send(e)} className="sticky bottom-0 flex items-end gap-2 bg-card py-1">
          <textarea
            aria-label="Message to the Orchestrator"
            rows={2}
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            className="min-h-11 w-full rounded-md border bg-background px-3 py-2 text-xs text-foreground"
          />
          <Button type="submit" disabled={busy || !draft.trim()} className="min-h-11">
            Send
          </Button>
        </form>
      ) : null}

      {live ? (
        <div className="flex flex-wrap gap-2">
          {agent?.state === "running" && (
            <Button
              type="button"
              variant="outline"
              disabled={busy}
              onClick={() => confirmThen("interrupt")}
              onBlur={() => setConfirming(null)}
              className="min-h-11"
            >
              {confirming === "interrupt" ? "Confirm interrupt" : "Interrupt"}
            </Button>
          )}
          <Button
            type="button"
            variant="destructive"
            disabled={busy}
            onClick={() => confirmThen("stop")}
            onBlur={() => setConfirming(null)}
            className="min-h-11"
          >
            {confirming === "stop" ? "Confirm stop" : "Stop"}
          </Button>
        </div>
      ) : agent ? (
        <Button
          type="button"
          variant="outline"
          disabled={busy}
          onClick={() => void control({ action: "relaunch" })}
          className="min-h-11 self-start"
        >
          Relaunch
        </Button>
      ) : null}
    </section>
  );
}
