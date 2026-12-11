import { NextResponse } from "next/server";
import { OrchestratorTranscriptUseCase } from "@/application/use-cases/factory-agent-control";
import { CliTandemGateway } from "@/infrastructure/tandem/cli-tandem-gateway";
import { sanitizedFactoryErrorResponse } from "@/infrastructure/tandem/factory-http-error";
import { FileWorkspaceRegistry } from "@/infrastructure/tandem/file-workspace-registry";

export async function GET(
  request: Request,
  props: { params: Promise<{ workspaceId: string; ideaId: string }> }
) {
  try {
    const { workspaceId, ideaId } = await props.params;
    const query = new URL(request.url).searchParams;
    const useCase = new OrchestratorTranscriptUseCase(
      new FileWorkspaceRegistry(),
      new CliTandemGateway()
    );
    const page = await useCase.execute(
      workspaceId,
      ideaId,
      Number(query.get("since") ?? 0),
      Number(query.get("limit") ?? 200)
    );
    return NextResponse.json(page);
  } catch (error: unknown) {
    return sanitizedFactoryErrorResponse(error);
  }
}
