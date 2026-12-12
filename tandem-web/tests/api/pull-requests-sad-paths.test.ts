import { describe, expect, it } from "bun:test";
import { NextRequest } from "next/server";
import { handleAuth } from "../../src/infrastructure/auth/auth-gate";
import { ListPullRequestsUseCase } from "../../src/application/use-cases/list-pull-requests";
import { CliTandemGateway } from "../../src/infrastructure/tandem/cli-tandem-gateway";
import {
  PullRequestsError,
  isSafePrUrl,
  parsePullRequestList,
  type PullRequestListResult,
} from "../../src/domain/models/pull-requests";
import * as route from "../../src/app/api/workspaces/[workspaceId]/pull-requests/route";

const WS_ID = "tandem-1111111111";
const TOKEN = "tandem_4f91c98de6b349f8bb1a457492cbb233";

const item = (url: string, number = 1) => ({
  number,
  title: "t",
  author: "a",
  state: "open" as const,
  is_draft: false,
  url,
  created_at: "2026-11-01T00:00:00Z",
  closed_at: null,
  merged_at: null,
  checks: { passed: 0, total: 0, failing: 0, pending: 0 },
  provider: "github" as const,
});

function result(urls: string[]): PullRequestListResult {
  return {
    schema: 1,
    state: "open",
    empty_message: "x",
    repos: [{ name: "r", status: "ok", reason: null, prs: urls.map((u, i) => item(u, i + 1)) }],
  };
}

const registry = {
  findById: async (id: string) =>
    id === WS_ID ? { id, name: "ws", path: "/tmp/ws", socket: "s", updated_at: 1 } : null,
} as never;

describe("pull requests: auth boundary", () => {
  it("rejects a request without a session with 401", () => {
    const res = handleAuth(
      new NextRequest(`http://100.64.0.2:3940/api/workspaces/${WS_ID}/pull-requests?state=open`),
      TOKEN
    );
    expect(res?.status).toBe(401);
  });
});

describe("pull requests: use case sad paths", () => {
  it("rejects traversal-style workspace ids", async () => {
    const uc = new ListPullRequestsUseCase(registry, {} as never);
    for (const bad of ["../etc", "tandem-1/../x", ""]) {
      await expect(uc.execute(bad, "open")).rejects.toMatchObject({ code: "invalid_input" });
    }
  });

  it("rejects injected or unknown state values", async () => {
    const uc = new ListPullRequestsUseCase(registry, {} as never);
    for (const bad of ["all;rm -rf /", "merged", "OPEN", ""]) {
      await expect(uc.execute(WS_ID, bad)).rejects.toMatchObject({ code: "invalid_input" });
    }
  });

  it("defaults to open when state is absent", async () => {
    let seen = "";
    const gateway = {
      listPullRequests: async (_p: string, s: string) => {
        seen = s;
        return result([]);
      },
    } as never;
    await new ListPullRequestsUseCase(registry, gateway).execute(WS_ID, null);
    expect(seen).toBe("open");
  });

  it("returns not_found for an unknown workspace", async () => {
    const uc = new ListPullRequestsUseCase(registry, {} as never);
    await expect(uc.execute("tandem-2222222222", "open")).rejects.toMatchObject({
      code: "not_found",
    });
  });

  it("drops pull requests whose url is not an https /pull/<n> url", async () => {
    const gateway = {
      listPullRequests: async () =>
        result([
          "javascript:alert(1)",
          "http://github.com/o/r/pull/2",
          "https://user:pw@github.com/o/r/pull/3",
          "https://github.com/o/r/issues/4",
          "https://github.com/o/r/pull/5?x=1",
          "https://github.com/o/r/pull/6",
        ]),
    } as never;
    const out = await new ListPullRequestsUseCase(registry, gateway).execute(WS_ID, "open");
    expect(out.repos[0].prs.map((p) => p.url)).toEqual(["https://github.com/o/r/pull/6"]);
  });

  it("isSafePrUrl handles non-strings and garbage", () => {
    expect(isSafePrUrl(undefined)).toBe(false);
    expect(isSafePrUrl("not a url")).toBe(false);
    expect(isSafePrUrl("https://github.com/o/r/pull/7")).toBe(true);
  });

  it("accepts GitLab merge request URLs, including nested groups, and nothing broader", () => {
    expect(isSafePrUrl("https://gitlab.com/g/r/-/merge_requests/7")).toBe(true);
    expect(isSafePrUrl("https://gitlab.corp.example/g/sub/deeper/r/-/merge_requests/7/")).toBe(true);
    for (const bad of [
      "https://gitlab.com/-/merge_requests/7",
      "https://gitlab.com/r/-/merge_requests/7",
      "https://gitlab.com/g/r/-/issues/7",
      "https://gitlab.com/g/r/merge_requests/7",
      "https://gitlab.com/g/r/-/merge_requests/7/diffs",
      "https://gitlab.com/g/r/-/merge_requests/x",
      "https://gitlab.com/g/r/-/merge_requests/7?x=1",
      "https://u:p@gitlab.com/g/r/-/merge_requests/7",
      "http://gitlab.com/g/r/-/merge_requests/7",
    ]) {
      expect(isSafePrUrl(bad)).toBe(false);
    }
  });

  it("keeps the provider and drops one it does not know", () => {
    const raw = (provider: unknown) => ({
      schema: 1,
      state: "open",
      empty_message: "",
      repos: [
        {
          name: "r",
          status: "ok",
          reason: null,
          prs: [{ ...item("https://gitlab.com/g/r/-/merge_requests/3", 3), provider }],
        },
      ],
    });
    expect(parsePullRequestList(raw("gitlab")).repos[0].prs[0].provider).toBe("gitlab");
    expect(parsePullRequestList(raw(undefined)).repos[0].prs[0].provider).toBe("github");
    expect(parsePullRequestList(raw("bitbucket")).repos[0].prs[0].provider).toBe("github");
  });
});

describe("pull requests: gateway", () => {
  const exec = (impl: (...a: unknown[]) => unknown) => impl as never;

  it("runs tandem with the exact argv and bounded timeout/buffer", async () => {
    const calls: unknown[][] = [];
    const gateway = new CliTandemGateway(
      "/bin/tandem",
      exec(async (...args: unknown[]) => {
        calls.push(args);
        return { stdout: JSON.stringify(result(["https://github.com/o/r/pull/1"])) };
      })
    );
    const out = await gateway.listPullRequests("/tmp/ws", "closed");
    expect(out.repos[0].prs).toHaveLength(1);
    const [bin, argv, opts] = calls[0] as [string, string[], Record<string, unknown>];
    expect(bin).toBe("/bin/tandem");
    expect(argv).toEqual(["prs", "list", "--state", "closed", "--json"]);
    expect(opts.timeout).toBe(30_000);
    expect(opts.maxBuffer).toBe(4 * 1024 * 1024);
    expect(opts.cwd).toBe("/tmp/ws");
  });

  it("maps a killed process to a timeout and hides stderr", async () => {
    const timeoutGw = new CliTandemGateway(
      "/bin/tandem",
      exec(async () => {
        throw Object.assign(new Error("boom ghp_SECRET /Users/x"), { killed: true });
      })
    );
    await expect(timeoutGw.listPullRequests("/tmp/ws", "open")).rejects.toMatchObject({
      code: "timeout",
    });

    const failGw = new CliTandemGateway(
      "/bin/tandem",
      exec(async () => {
        throw Object.assign(new Error("boom ghp_SECRET /Users/x"), { stderr: "ghp_SECRET" });
      })
    );
    const err = await failGw.listPullRequests("/tmp/ws", "open").catch((e) => e);
    expect(err).toBeInstanceOf(PullRequestsError);
    expect(err.message).not.toContain("ghp_SECRET");
    expect(err.message).not.toContain("/Users");
  });

  it("rejects malformed json", async () => {
    const gw = new CliTandemGateway("/bin/tandem", exec(async () => ({ stdout: "{not json" })));
    await expect(gw.listPullRequests("/tmp/ws", "open")).rejects.toMatchObject({
      code: "internal_error",
    });
    expect(() => parsePullRequestList({ schema: 2, repos: [] })).toThrow(PullRequestsError);
  });
});

describe("pull requests: route", () => {
  const call = (workspaceId: string, query = "") =>
    route.GET(
      new Request(`http://localhost/api/workspaces/${workspaceId}/pull-requests${query}`),
      { params: Promise.resolve({ workspaceId }) }
    );

  it("returns 400 with the error envelope for bad id and bad state", async () => {
    const badId = await call("..%2Fetc");
    expect(badId.status).toBe(400);
    expect((await badId.json()).error.code).toBe("BAD_REQUEST");

    const badState = await call(WS_ID, "?state=all%3Brm");
    expect(badState.status).toBe(400);
    expect((await badState.json()).error.message).toContain("state");
  });
});
