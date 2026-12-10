import { describe, expect, it } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { UpdateFactorySettingsUseCase } from "../src/application/use-cases/factory-settings";
import { AssignStageUseCase } from "../src/application/use-cases/factory-team";
import { StartFactoryIdeaUseCase } from "../src/application/use-cases/factory-ideas";
import { NewIdeaDialog } from "../src/components/factory/new-idea-dialog";
import {
  FACTORY_CLIS,
  FACTORY_ENABLED_CLIS,
  factoryCliDisabledReason,
  isFactoryCliEnabled,
} from "../src/domain/models/factory";
import type { ITandemGateway } from "../src/domain/ports/tandem-gateway";
import type { IWorkspaceRegistry } from "../src/domain/ports/workspace-registry";

const AGY_REASON = "Gemini (agy) is disabled in Factory Mode for now";

const registry = {
  findById: async (id: string) =>
    id === "tandem-1111111111" ? { id, name: "ws", path: "/ws" } : null,
} as unknown as IWorkspaceRegistry;

const neverGateway = new Proxy(
  {},
  {
    get: () => async () => {
      throw new Error("gateway must not be called for a disabled CLI");
    },
  }
) as unknown as ITandemGateway;

describe("Factory provider flag", () => {
  it("keeps agy known but disabled", () => {
    expect([...FACTORY_CLIS]).toEqual(["claude", "agy", "opencode"]);
    expect([...FACTORY_ENABLED_CLIS]).toEqual(["claude", "opencode"]);
    expect(isFactoryCliEnabled("agy")).toBe(false);
    expect(isFactoryCliEnabled("claude")).toBe(true);
    expect(factoryCliDisabledReason("agy")).toBe(AGY_REASON);
    expect(factoryCliDisabledReason("opencode")).toBeNull();
  });

  it("rejects agy as default_worker_cli", async () => {
    const uc = new UpdateFactorySettingsUseCase(registry, neverGateway);
    await expect(
      uc.execute("tandem-1111111111", { default_worker_cli: "agy" } as never)
    ).rejects.toMatchObject({ code: "invalid_input", message: expect.stringContaining(AGY_REASON) });
  });

  it("rejects agy stage assignments", async () => {
    const uc = new AssignStageUseCase(registry, neverGateway);
    await expect(
      uc.execute("tandem-1111111111", "r-4h8k2m1x", {
        stage: "develop",
        cli: "agy",
        model: "gemini-2.5-pro",
      })
    ).rejects.toThrow(AGY_REASON);
  });

  it("rejects agy Orchestrators", async () => {
    const uc = new StartFactoryIdeaUseCase(registry, neverGateway);
    await expect(
      uc.execute("tandem-1111111111", { cli: "agy", model: "gemini-2.5-pro" })
    ).rejects.toThrow(AGY_REASON);
  });

  it("renders agy as a disabled option in the new idea dialog", () => {
    const html = renderToStaticMarkup(
      createElement(NewIdeaDialog, {
        open: true,
        onOpenChange: () => {},
        onStartIdea: async () => {
          throw new Error("unused");
        },
      })
    );
    expect(html).toMatch(/<option[^>]*value="agy"[^>]*disabled[^>]*>|<option[^>]*disabled[^>]*value="agy"/);
    expect(html).toContain("Gemini (agy) — disabled for now");
  });
});
