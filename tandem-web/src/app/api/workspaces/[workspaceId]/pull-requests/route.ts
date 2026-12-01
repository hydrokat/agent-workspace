import { NextResponse } from "next/server";
import { ListPullRequestsUseCase } from "@/application/use-cases/list-pull-requests";
import { PullRequestsError } from "@/domain/models/pull-requests";
import { CliTandemGateway } from "@/infrastructure/tandem/cli-tandem-gateway";
import { FileWorkspaceRegistry } from "@/infrastructure/tandem/file-workspace-registry";

const STATUS_BY_CODE = {
  invalid_input: { status: 400, code: "BAD_REQUEST" },
  not_found: { status: 404, code: "NOT_FOUND" },
  timeout: { status: 504, code: "GATEWAY_TIMEOUT" },
  internal_error: { status: 500, code: "INTERNAL_ERROR" },
} as const;

/**
 * GET /api/workspaces/:workspaceId/pull-requests?state=open|closed
 * Responds with the `tandem prs list --json` contract. Errors use the
 * `{ error: { code, message } }` envelope with sanitized messages.
 */
export async function GET(
  request: Request,
  props: { params: Promise<{ workspaceId: string }> }
) {
  try {
    const { workspaceId } = await props.params;
    const state = new URL(request.url).searchParams.get("state");
    const useCase = new ListPullRequestsUseCase(new FileWorkspaceRegistry(), new CliTandemGateway());
    return NextResponse.json(await useCase.execute(workspaceId, state));
  } catch (error: unknown) {
    const known = error instanceof PullRequestsError ? error : null;
    const mapped = STATUS_BY_CODE[known?.code ?? "internal_error"];
    return NextResponse.json(
      {
        error: {
          code: mapped.code,
          message: known?.message ?? "Could not list pull requests",
        },
      },
      { status: mapped.status }
    );
  }
}
