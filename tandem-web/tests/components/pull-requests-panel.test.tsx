import { afterEach, describe, expect, it } from "bun:test";
import React from "react";
import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { PullRequestsPanel } from "../../src/components/pull-requests/pull-requests-panel";
import { formatPrWhen, PR_EMPTY_MESSAGE, type PullRequestListResult, type PullRequestItem } from "../../src/domain/models/pull-requests";

useDom();
afterEach(cleanup);

const screen = new Proxy({} as ReturnType<typeof within>, {
  get: (_t, prop) => (within(document.body) as never)[prop],
});

const NOW = new Date("2026-11-30T00:00:00Z");

function pr(n: number, over: Partial<PullRequestItem> = {}): PullRequestItem {
  return {
    number: n,
    title: `title ${n}`,
    author: "hydrokat",
    state: "open",
    is_draft: false,
    url: `https://github.com/o/r/pull/${n}`,
    created_at: "2026-10-24T09:12:00Z",
    closed_at: null,
    merged_at: null,
    checks: { passed: 0, total: 3, failing: 3, pending: 0 },
    provider: "github",
    ...over,
  };
}

function data(state: "open" | "closed", repos: PullRequestListResult["repos"]): PullRequestListResult {
  return { schema: 1, state, empty_message: PR_EMPTY_MESSAGE, repos };
}

const REPOS = [
  { name: "ws", status: "ok" as const, reason: null, prs: [pr(27, { title: "ci: move all jobs to the self-hosted fleet-ci runner" })] },
  { name: "pkg", status: "ok" as const, reason: null, prs: [pr(28, { is_draft: true, checks: { passed: 1, total: 3, failing: 0, pending: 2 } })] },
  { name: "empty", status: "ok" as const, reason: null, prs: [] },
  { name: "broken", status: "unavailable" as const, reason: "gh_missing", prs: [] },
];

describe("PullRequestsPanel", () => {
  it("renders repository tabs, the filter and GitHub-style rows", async () => {
    const fetcher = async () => data("open", REPOS);
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={fetcher} now={NOW} />);

    await screen.findByText("ci: move all jobs to the self-hosted fleet-ci runner");
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["ws", "pkg", "empty", "broken"]);
    expect(screen.getByRole("radiogroup")).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Open" }).getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText(/#27/)).toBeTruthy();
    expect(screen.getByText(/hydrokat opened on Oct 24/)).toBeTruthy();
    expect(screen.getByLabelText("0 of 3 checks passed")).toBeTruthy();
  });

  it("rows are new-tab links with safe rel attributes", async () => {
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={async () => data("open", REPOS)} now={NOW} />);
    const row = (await screen.findAllByRole("link"))[0];
    expect(row.getAttribute("href")).toBe("https://github.com/o/r/pull/27");
    expect(row.getAttribute("target")).toBe("_blank");
    expect(row.getAttribute("rel")).toBe("noopener noreferrer");
    expect(row.getAttribute("aria-label")).toContain("Pull request #27");
  });

  it("switches repositories by click and by keyboard", async () => {
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={async () => data("open", REPOS)} now={NOW} />);
    await screen.findByText(/ci: move all jobs/);
    const [wsTab, pkgTab] = screen.getAllByRole("tab");

    fireEvent.click(pkgTab);
    expect(await screen.findByText("title 28")).toBeTruthy();
    expect(screen.getByText("Draft")).toBeTruthy();
    expect(pkgTab.getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(pkgTab, { key: "ArrowLeft" });
    expect(wsTab.getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(wsTab, { key: "End" });
    expect(screen.getAllByRole("tab")[3].getAttribute("aria-selected")).toBe("true");
  });

  it("shows the fixed message for repos with no PRs or an unavailable CLI", async () => {
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={async () => data("open", REPOS)} now={NOW} />);
    await screen.findByText(/ci: move all jobs/);
    const tabs = screen.getAllByRole("tab");

    fireEvent.click(tabs[2]);
    expect(await screen.findByText(PR_EMPTY_MESSAGE)).toBeTruthy();
    fireEvent.click(tabs[3]);
    expect(await screen.findByText(PR_EMPTY_MESSAGE)).toBeTruthy();
    expect(PR_EMPTY_MESSAGE).toBe("Your repository does not have PRs or your CLI is not yet configured.");
  });

  it("refetches with state=closed when the filter changes and shows merged/closed verbs", async () => {
    const asked: string[] = [];
    const fetcher = async (_id: string, state: "open" | "closed") => {
      asked.push(state);
      return state === "open"
        ? data("open", REPOS)
        : data("closed", [{ name: "ws", status: "ok", reason: null, prs: [pr(20, { state: "merged", merged_at: "2026-11-02T10:00:00Z", title: "fix: stale sidebar" }), pr(21, { state: "closed", closed_at: "2026-10-30T10:00:00Z", title: "wip: abandoned" })] }]);
    };
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={fetcher} now={NOW} />);
    await screen.findByText(/ci: move all jobs/);

    fireEvent.click(screen.getByRole("radio", { name: "Closed" }));
    await screen.findByText("fix: stale sidebar");
    expect(asked).toEqual(["open", "closed"]);
    expect(screen.getByText(/hydrokat merged 3 weeks ago/)).toBeTruthy();
    expect(screen.getByText(/hydrokat closed on Oct 30/)).toBeTruthy();
  });

  it("shows a loading skeleton, then an error with retry", async () => {
    let calls = 0;
    const fetcher = async () => {
      calls += 1;
      if (calls === 1) throw new Error("nope");
      return data("open", REPOS);
    };
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={fetcher} now={NOW} />);
    expect(screen.getByLabelText("Loading pull requests")).toBeTruthy();
    expect((await screen.findByRole("alert")).textContent).toContain("Couldn't load pull requests.");

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await screen.findByText(/ci: move all jobs/);
    expect(calls).toBe(2);
  });

  it("asks for a workspace when none is selected and never fetches", () => {
    let called = false;
    render(<PullRequestsPanel workspaceId={null} fetcher={async () => { called = true; return data("open", []); }} />);
    expect(screen.getByText("Select a workspace to see pull requests.")).toBeTruthy();
    expect(called).toBe(false);
  });

  it("renders hostile titles as inert text", async () => {
    const hostile = '<img src=x onerror=alert(1)>';
    render(
      <PullRequestsPanel
        workspaceId="tandem-1111111111"
        fetcher={async () => data("open", [{ name: "ws", status: "ok", reason: null, prs: [pr(1, { title: hostile })] }])}
        now={NOW}
      />
    );
    await screen.findByText(hostile);
    expect(document.querySelector("img")).toBeNull();
  });

  it("shows the empty message when there are no repositories", async () => {
    render(<PullRequestsPanel workspaceId="tandem-1111111111" fetcher={async () => data("open", [])} now={NOW} />);
    await waitFor(() => expect(screen.getByText(PR_EMPTY_MESSAGE)).toBeTruthy());
    expect(screen.queryByRole("tablist")).toBeNull();
  });
});

describe("formatPrWhen", () => {
  it("follows the GitHub relative format", () => {
    expect(formatPrWhen("2026-11-29T23:59:30Z", NOW)).toBe("just now");
    expect(formatPrWhen("2026-11-29T22:00:00Z", NOW)).toBe("2 hours ago");
    expect(formatPrWhen("2026-11-29T00:00:00Z", NOW)).toBe("1 day ago");
    expect(formatPrWhen("2026-11-10T00:00:00Z", NOW)).toBe("2 weeks ago");
    expect(formatPrWhen("2026-10-24T09:12:00Z", NOW)).toBe("on Oct 24");
    expect(formatPrWhen("2025-10-24T09:12:00Z", NOW)).toBe("on Oct 24, 2025");
    expect(formatPrWhen("garbage", NOW)).toBe("");
    expect(formatPrWhen(null, NOW)).toBe("");
  });
});
