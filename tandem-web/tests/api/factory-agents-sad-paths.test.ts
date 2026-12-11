import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { NextRequest } from "next/server";
import * as controlRoute from "../../src/app/api/workspaces/[workspaceId]/factory/agents/[agentId]/control/route";
import * as transcriptRoute from "../../src/app/api/workspaces/[workspaceId]/factory/ideas/[ideaId]/orchestrator/transcript/route";
import { AgentControlUseCase, OrchestratorTranscriptUseCase } from "../../src/application/use-cases/factory-agent-control";
import { FactoryGatewayError } from "../../src/domain/models/factory";
import type { ITandemGateway } from "../../src/domain/ports/tandem-gateway";
import type { IWorkspaceRegistry } from "../../src/domain/ports/workspace-registry";
import { sanitizedFactoryErrorResponse } from "../../src/infrastructure/tandem/factory-http-error";
import { RateLimiter } from "../../src/infrastructure/tandem/rate-limiter";

const WORKSPACE_ID = "tandem-aaaaaaaaaa";
const IDEA = "i-7k2m9q4d";

const REGISTRY: IWorkspaceRegistry = {
  listActive: async () => [],
  findById: async (id) =>
    id === WORKSPACE_ID
      ? { id, name: "w", path: "/tmp/w", socket: id, addedAt: "", updated_at: 1 }
      : null,
};

describe("agent control and transcript routes", () => {
  let stateDir: string;
  const origXdg = process.env.XDG_STATE_HOME;

  beforeEach(async () => {
    stateDir = await mkdtemp(join(tmpdir(), "tandem-agents-api-"));
    await mkdir(join(stateDir, "workspace"));
    await mkdir(join(stateDir, "tandem"));
    await writeFile(
      join(stateDir, "tandem", "workspaces.json"),
      JSON.stringify({
        workspaces: [
          {
            id: WORKSPACE_ID,
            name: "agents-api",
            path: join(stateDir, "workspace"),
            socket: WORKSPACE_ID,
            updated_at: 1700000000,
          },
        ],
      })
    );
    process.env.XDG_STATE_HOME = stateDir;
  });

  afterEach(async () => {
    if (origXdg === undefined) delete process.env.XDG_STATE_HOME;
    else process.env.XDG_STATE_HOME = origXdg;
    await rm(stateDir, { recursive: true, force: true });
  });

  const control = (workspaceId: string, agentId: string, body: unknown) =>
    controlRoute.POST(
      new NextRequest("http://localhost/control", { method: "POST", body: JSON.stringify(body) }),
      { params: Promise.resolve({ workspaceId, agentId }) }
    );

  it("control_route_rejects_invalid_workspace", async () => {
    const res = await control("tandem-bbbbbbbbbb", `orchestrator:${IDEA}`, { action: "interrupt" });
    expect(res.status).toBe(404);
  });

  it("control_route_rejects_oversize_and_bad_ids", async () => {
    const target = `orchestrator:${IDEA}`;
    const cases: Array<[string, unknown]> = [
      ["../../etc", { action: "interrupt" }],
      ["orchestrator:--help", { action: "interrupt" }],
      ["--actor", { action: "interrupt" }],
      [target, { action: "message", message: "x".repeat(65_537) }],
      [target, { action: "message", message: "   " }],
      [target, { action: "rm" }],
      [target, { action: "permission", requestId: "not-a-uuid", decision: "allow" }],
      [target, { action: "permission", requestId: "11111111-2222-4333-8444-555555555555", decision: "yes" }],
      ["r-4h8k2m1x.develop.1", { action: "relaunch" }],
      ["r-4h8k2m1x.develop.1", { action: "permission", requestId: "11111111-2222-4333-8444-555555555555", decision: "allow" }],
    ];
    for (const [agentId, body] of cases) {
      const res = await control(WORKSPACE_ID, agentId, body);
      expect([agentId, JSON.stringify(body).slice(0, 40), res.status]).toEqual([
        agentId,
        JSON.stringify(body).slice(0, 40),
        400,
      ]);
    }
  });

  it("transcript_route_idor_rejected", async () => {
    const get = (workspaceId: string, ideaId: string) =>
      transcriptRoute.GET(new NextRequest("http://localhost/transcript"), {
        params: Promise.resolve({ workspaceId, ideaId }),
      });
    expect((await get("tandem-bbbbbbbbbb", IDEA)).status).toBe(404);
    expect((await get(WORKSPACE_ID, "../i-7k2m9q4d")).status).toBe(400);
  });
});

describe("agent use cases", () => {
  const sent: unknown[] = [];
  const gateway = {
    factoryAgentControl: async (...args: unknown[]) => {
      sent.push(args);
    },
    factoryOrchestratorTranscript: async (_path: string, ideaId: string, since: number, limit: number) => {
      sent.push([since, limit]);
      return { idea_id: ideaId, entries: [], last_seq: since, agent: null };
    },
  } as unknown as ITandemGateway;

  beforeEach(() => {
    sent.length = 0;
  });

  it("control_route_rate_limited", async () => {
    let now = 0;
    const limiter = new RateLimiter(2, 1000, () => now);
    const useCase = new AgentControlUseCase(REGISTRY, gateway, limiter);
    const interrupt = () => useCase.execute(WORKSPACE_ID, `orchestrator:${IDEA}`, { action: "interrupt" });
    await interrupt();
    await interrupt();
    await expect(interrupt()).rejects.toMatchObject({ code: "rate_limited" });
    expect(sent).toHaveLength(2);
    now = 1001;
    await interrupt();
    expect(sent).toHaveLength(3);
  });

  it("transcript_route_pages_and_caps", async () => {
    const useCase = new OrchestratorTranscriptUseCase(REGISTRY, gateway);
    await useCase.execute(WORKSPACE_ID, IDEA, 7, 9999);
    await useCase.execute(WORKSPACE_ID, IDEA, Number.NaN, Number.NaN);
    expect(sent).toEqual([
      [7, 500],
      [0, 200],
    ]);
  });

  it("errors_are_sanitized", async () => {
    for (const error of [
      new Error("ENOENT /Users/someone/secret/path"),
      new FactoryGatewayError("internal_error", "panic at /Users/someone/secret/path"),
    ]) {
      const res = sanitizedFactoryErrorResponse(error);
      expect(res.status).toBe(500);
      expect(await res.text()).not.toContain("secret");
    }
    const limited = sanitizedFactoryErrorResponse(new FactoryGatewayError("rate_limited", "slow down"));
    expect(limited.status).toBe(429);
  });
});
