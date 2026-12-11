import {
  FactoryGatewayError,
  isValidAgentMessage,
  isValidAgentTarget,
  isValidIdeaId,
  isValidPermissionRequestId,
  orchestratorIdeaId,
  type AgentControlRequest,
  type ClaudeKeyStatus,
  type TranscriptPage,
} from "@/domain/models/factory";
import type { ITandemGateway } from "@/domain/ports/tandem-gateway";
import type { IWorkspaceRegistry } from "@/domain/ports/workspace-registry";
import { agentControlLimiter, type RateLimiter } from "@/infrastructure/tandem/rate-limiter";

const ACTIONS = ["message", "interrupt", "stop", "permission", "relaunch"];
const DECISIONS = ["allow", "always", "deny"];

async function requireWorkspace(registry: IWorkspaceRegistry, workspaceId: string) {
  const workspace = await registry.findById(workspaceId);
  if (!workspace) {
    throw new FactoryGatewayError("not_found", "Workspace not found");
  }
  return workspace;
}

function invalid(message: string): never {
  throw new FactoryGatewayError("invalid_input", message);
}

function checkRequest(agentId: string, request: AgentControlRequest): void {
  if (!isValidAgentTarget(agentId)) invalid("Invalid agent id");
  if (!ACTIONS.includes(request.action)) invalid("Unknown action");
  if (request.action === "message") {
    if (typeof request.message !== "string" || !isValidAgentMessage(request.message)) {
      invalid("Message must be non-empty and at most 64 KiB");
    }
  }
  if (request.action === "relaunch" && orchestratorIdeaId(agentId) === null) {
    invalid("Relaunch a worker from its run");
  }
  if (request.action === "permission") {
    if (orchestratorIdeaId(agentId) === null) invalid("Only an Orchestrator asks for permission");
    if (!isValidPermissionRequestId(request.requestId ?? "")) invalid("Invalid request id");
    if (!DECISIONS.includes(request.decision ?? "")) invalid("Invalid decision");
  }
}

export class AgentControlUseCase {
  constructor(
    private readonly registry: IWorkspaceRegistry,
    private readonly gateway: ITandemGateway,
    private readonly limiter: RateLimiter = agentControlLimiter
  ) {}

  async execute(workspaceId: string, agentId: string, request: AgentControlRequest): Promise<void> {
    checkRequest(agentId, request);
    const workspace = await requireWorkspace(this.registry, workspaceId);
    if (!this.limiter.take(workspace.id)) {
      throw new FactoryGatewayError("rate_limited", "Too many agent commands. Wait a moment.");
    }
    if (!this.gateway.factoryAgentControl) {
      throw new FactoryGatewayError("internal_error", "Agent control unavailable");
    }
    await this.gateway.factoryAgentControl(workspace.path, agentId, request);
  }
}

export class OrchestratorTranscriptUseCase {
  constructor(
    private readonly registry: IWorkspaceRegistry,
    private readonly gateway: ITandemGateway
  ) {}

  async execute(
    workspaceId: string,
    ideaId: string,
    since: number,
    limit: number
  ): Promise<TranscriptPage> {
    if (!isValidIdeaId(ideaId)) invalid("Invalid idea id");
    const workspace = await requireWorkspace(this.registry, workspaceId);
    if (!this.gateway.factoryOrchestratorTranscript) {
      throw new FactoryGatewayError("internal_error", "Transcript unavailable");
    }
    return this.gateway.factoryOrchestratorTranscript(
      workspace.path,
      ideaId,
      Number.isSafeInteger(since) && since > 0 ? since : 0,
      Number.isSafeInteger(limit) && limit > 0 ? Math.min(limit, 500) : 200
    );
  }
}

export class ClaudeKeyStatusUseCase {
  constructor(
    private readonly registry: IWorkspaceRegistry,
    private readonly gateway: ITandemGateway
  ) {}

  async execute(workspaceId: string): Promise<ClaudeKeyStatus> {
    const workspace = await requireWorkspace(this.registry, workspaceId);
    if (!this.gateway.factoryClaudeKeyStatus) {
      throw new FactoryGatewayError("internal_error", "Key status unavailable");
    }
    return this.gateway.factoryClaudeKeyStatus(workspace.path);
  }
}
