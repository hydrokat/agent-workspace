import { NextResponse } from "next/server";
import { ClaudeKeyStatusUseCase } from "@/application/use-cases/factory-agent-control";
import { CliTandemGateway } from "@/infrastructure/tandem/cli-tandem-gateway";
import { sanitizedFactoryErrorResponse } from "@/infrastructure/tandem/factory-http-error";
import { FileWorkspaceRegistry } from "@/infrastructure/tandem/file-workspace-registry";

export async function GET(
  _request: Request,
  props: { params: Promise<{ workspaceId: string }> }
) {
  try {
    const { workspaceId } = await props.params;
    const useCase = new ClaudeKeyStatusUseCase(new FileWorkspaceRegistry(), new CliTandemGateway());
    return NextResponse.json(await useCase.execute(workspaceId));
  } catch (error: unknown) {
    return sanitizedFactoryErrorResponse(error);
  }
}
