import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { UpdateFactorySettingsUseCase } from "../../src/application/use-cases/factory-settings";
import { FactorySettingsCard } from "../../src/components/factory/factory-settings";
import type { FactorySettings } from "../../src/domain/models/factory";
import type { ITandemGateway } from "../../src/domain/ports/tandem-gateway";
import type { IWorkspaceRegistry } from "../../src/domain/ports/workspace-registry";
import { AuthRiskProvider } from "../../src/hooks/use-auth-risk";

useDom();
const body = () => within(document.body);

const SETTINGS: FactorySettings = {
  version: 1,
  max_parallel_agents: 2,
  default_temperature: 0.2,
  default_workflow: "default-delivery",
  max_review_rounds: 2,
  approval_grace_secs: 60,
  default_budget: { max_cost_usd: null, max_duration_secs: null, max_retries: null },
  claude_auth_mode: "subscription",
  claude_api_key_env: "ANTHROPIC_API_KEY",
  claude_api_key_keychain_service: "tandem-anthropic-api-key",
  model_tiers: {},
  checks: {},
  deploy_commands: {},
};

const realFetch = globalThis.fetch;
let puts: Array<Record<string, unknown>> = [];
let keyFound = true;

beforeEach(() => {
  puts = [];
  keyFound = true;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });
    if (init?.method === "PUT") {
      const update = JSON.parse(String(init.body));
      puts.push(update);
      return json({ settings: { ...SETTINGS, ...update } });
    }
    if (url.endsWith("/settings/claude-key")) {
      return json({
        mode: "subscription",
        env_name: "ANTHROPIC_API_KEY",
        keychain_service: "tandem-anthropic-api-key",
        found: keyFound,
        source: keyFound ? "env ANTHROPIC_API_KEY" : null,
        error: keyFound ? null : "no Claude API key found",
      });
    }
    if (url.endsWith("/login/risk")) {
      const risky = puts.length === 0;
      return json({
        risks: [
          {
            cli: "claude",
            signed_in: true,
            method: risky ? "api-key" : "subscription",
            risk: risky ? "ok" : "risky",
            acknowledged_on: null,
          },
        ],
      });
    }
    return json({ providers: [], logins: [] });
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
  cleanup();
});

const mount = (settings: FactorySettings = SETTINGS) =>
  render(
    <AuthRiskProvider workspaceId="ws-1">
      <FactorySettingsCard workspaceId="ws-1" initialData={{ settings, workflows: [] }} />
    </AuthRiskProvider>
  );

describe("Claude sign-in settings", () => {
  it("offers both modes and never asks for or shows a key", async () => {
    mount();
    const subscription = body().getByRole("radio", { name: /Subscription/ }) as HTMLInputElement;
    expect(subscription.checked).toBe(true);
    expect(body().queryByLabelText("Key environment variable")).toBeNull();
    fireEvent.click(body().getByRole("radio", { name: /API key/ }));
    expect(body().getByLabelText("Key environment variable")).toBeTruthy();
    await waitFor(() => expect(document.body.textContent).toContain("Key found: env ANTHROPIC_API_KEY"));
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(document.body.textContent).not.toContain("sk-ant");
  });

  it("says when no key can be found", async () => {
    keyFound = false;
    mount({ ...SETTINGS, claude_auth_mode: "api_key" });
    await waitFor(() => expect(document.body.textContent).toContain("No key found"));
  });

  it("saves the mode and then shows the sign-in risk warning", async () => {
    mount();
    fireEvent.click(body().getByRole("radio", { name: /API key/ }));
    fireEvent.click(body().getByRole("button", { name: "Save changes" }));
    await waitFor(() => expect(puts).toHaveLength(1));
    expect(puts[0].claude_auth_mode).toBe("api_key");
    await waitFor(() => expect(body().getByRole("button", { name: "Review risk…" })).toBeTruthy());
  });

  it("accepts the sign-in settings and refuses bad names", async () => {
    const set: string[][] = [];
    const gateway = {
      factoryGetSettings: async () => SETTINGS,
      factorySetSetting: async (_path: string, key: string, value: string) => {
        set.push([key, value]);
        return { key, old_value: "", new_value: value, actor: "web", settings: SETTINGS };
      },
    } as unknown as ITandemGateway;
    const registry = { findById: async () => ({ path: "/tmp/w" }) } as unknown as IWorkspaceRegistry;
    const update = new UpdateFactorySettingsUseCase(registry, gateway);

    await update.execute("ws-1", { claude_auth_mode: "api_key", claude_api_key_env: "MY_KEY" });
    expect(set).toEqual([
      ["claude_auth_mode", "api_key"],
      ["claude_api_key_env", "MY_KEY"],
    ]);
    for (const bad of [
      { claude_auth_mode: "oauth" },
      { claude_api_key_env: "--actor" },
      { claude_api_key_keychain_service: "a/../b" },
    ]) {
      await expect(update.execute("ws-1", bad)).rejects.toMatchObject({ code: "invalid_input" });
    }
    expect(set).toHaveLength(2);
  });
});
