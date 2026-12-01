import { isValidWorkspaceId } from "../../domain/models/workspace";
import {
  PullRequestsError,
  isSafePrUrl,
  parseStateFilter,
  type PullRequestListResult,
} from "../../domain/models/pull-requests";
import type { ITandemGateway } from "../../domain/ports/tandem-gateway";
import type { IWorkspaceRegistry } from "../../domain/ports/workspace-registry";

export class ListPullRequestsUseCase {
  constructor(
    private readonly registry: IWorkspaceRegistry,
    private readonly gateway: ITandemGateway
  ) {}

  async execute(workspaceId: string, stateParam: string | null): Promise<PullRequestListResult> {
    if (!isValidWorkspaceId(workspaceId)) {
      throw new PullRequestsError("invalid_input", "Invalid workspace ID");
    }
    const state = parseStateFilter(stateParam);
    if (state === null) {
      throw new PullRequestsError("invalid_input", "state must be 'open' or 'closed'");
    }
    const workspace = await this.registry.findById(workspaceId);
    if (!workspace) {
      throw new PullRequestsError("not_found", "Workspace not found");
    }

    const result = await this.gateway.listPullRequests(workspace.path, state);
    return {
      ...result,
      repos: result.repos.map((repo) => ({
        ...repo,
        prs: repo.prs.filter((pr) => isSafePrUrl(pr.url)),
      })),
    };
  }
}
