import { NextResponse } from "next/server";
import { AgentControlUseCase } from "@/application/use-cases/factory-agent-control";
import type { AgentControlRequest } from "@/domain/models/factory";
import { CliTandemGateway } from "@/infrastructure/tandem/cli-tandem-gateway";
import { sanitizedFactoryErrorResponse } from "@/infrastructure/tandem/factory-http-error";
import { FileWorkspaceRegistry } from "@/infrastructure/tandem/file-workspace-registry";

export async function POST(
  request: Request,
  props: { params: Promise<{ workspaceId: string; agentId: string }> }
) {
  try {
    const { workspaceId, agentId } = await props.params;
    const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
    const text = (value: unknown) => (typeof value === "string" ? value : undefined);
    const useCase = new AgentControlUseCase(new FileWorkspaceRegistry(), new CliTandemGateway());
    await useCase.execute(workspaceId, agentId.replace(/%3A/gi, ":"), {
      action: text(body.action) as AgentControlRequest["action"],
      message: text(body.message),
      requestId: text(body.requestId),
      decision: text(body.decision) as AgentControlRequest["decision"],
    });
    return NextResponse.json({ ok: true });
  } catch (error: unknown) {
    return sanitizedFactoryErrorResponse(error);
  }
}
