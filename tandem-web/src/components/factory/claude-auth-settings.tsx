"use client";

import { useEffect, useState } from "react";
import { Input } from "@/components/ui/input";
import type { ClaudeKeyStatus } from "@/domain/models/factory";
import { AuthRiskNotice } from "./auth-risk-dialog";

export interface ClaudeAuthDraft {
  claude_auth_mode: "subscription" | "api_key";
  claude_api_key_env: string;
  claude_api_key_keychain_service: string;
}

interface ClaudeAuthSettingsProps {
  workspaceId: string;
  draft: ClaudeAuthDraft;
  /** Changes when the saved sign-in settings do, so key presence is read again. */
  savedKey: string;
  onChange: (change: Partial<ClaudeAuthDraft>) => void;
}

const MODES = [
  { value: "subscription", label: "Subscription", hint: "Use Claude Code's own sign-in." },
  { value: "api_key", label: "API key", hint: "Use a key from the host environment or keychain." },
] as const;

export function ClaudeAuthSettings({
  workspaceId,
  draft,
  savedKey,
  onChange,
}: ClaudeAuthSettingsProps) {
  const [status, setStatus] = useState<ClaudeKeyStatus | null>(null);
  const usesKey = draft.claude_auth_mode === "api_key";

  useEffect(() => {
    if (!usesKey) return;
    let cancelled = false;
    setStatus(null);
    fetch(`/api/workspaces/${encodeURIComponent(workspaceId)}/factory/settings/claude-key`, {
      cache: "no-store",
    })
      .then(async (res) => (res.ok ? ((await res.json()) as ClaudeKeyStatus) : null))
      .then((next) => {
        if (!cancelled) setStatus(next);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [workspaceId, usesKey, savedKey]);

  return (
    <fieldset className="flex flex-col gap-2 rounded-md border p-3">
      <legend className="px-1 text-xs font-semibold text-foreground">Claude sign-in</legend>
      {MODES.map((mode) => (
        <label key={mode.value} className="flex min-h-11 items-center gap-2 text-xs">
          <input
            type="radio"
            name="claude-auth-mode"
            value={mode.value}
            checked={draft.claude_auth_mode === mode.value}
            onChange={() => onChange({ claude_auth_mode: mode.value })}
          />
          <span className="font-semibold text-foreground">{mode.label}</span>
          <span className="text-muted-foreground">{mode.hint}</span>
        </label>
      ))}

      {usesKey && (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label className="flex flex-col gap-1 text-[11px] text-muted-foreground">
              Key environment variable
              <Input
                value={draft.claude_api_key_env}
                onChange={(e) => onChange({ claude_api_key_env: e.target.value })}
                className="font-mono text-xs"
              />
            </label>
            <label className="flex flex-col gap-1 text-[11px] text-muted-foreground">
              Keychain service name
              <Input
                value={draft.claude_api_key_keychain_service}
                onChange={(e) => onChange({ claude_api_key_keychain_service: e.target.value })}
                className="font-mono text-xs"
              />
            </label>
          </div>
          <p aria-live="polite" className="text-[11px] text-muted-foreground">
            {status === null
              ? ""
              : status.found
                ? `Key found: ${status.source}`
                : `No key found. ${status.error ?? ""}`}
          </p>
          <p className="text-[11px] text-muted-foreground">
            The key is never entered or stored here. Set it on the host.
          </p>
        </>
      )}

      <AuthRiskNotice cli="claude" />
    </fieldset>
  );
}
