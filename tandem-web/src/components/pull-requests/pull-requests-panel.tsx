"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, GitPullRequest, RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import {
  PR_EMPTY_MESSAGE,
  type PrStateFilter,
  type PullRequestListResult,
} from "@/domain/models/pull-requests";
import { PrRow } from "./pr-row";

export type PullRequestsFetcher = (
  workspaceId: string,
  state: PrStateFilter
) => Promise<PullRequestListResult>;

export const fetchPullRequests: PullRequestsFetcher = async (workspaceId, state) => {
  const res = await fetch(
    `/api/workspaces/${encodeURIComponent(workspaceId)}/pull-requests?state=${state}`
  );
  const body = await res.json().catch(() => null);
  if (!res.ok) {
    throw new Error(body?.error?.message || `Request failed (${res.status})`);
  }
  return body as PullRequestListResult;
};

interface PullRequestsPanelProps {
  workspaceId: string | null;
  fetcher?: PullRequestsFetcher;
  now?: Date;
}

const FILTERS: { id: PrStateFilter; label: string }[] = [
  { id: "open", label: "Open" },
  { id: "closed", label: "Closed" },
];

export function PullRequestsPanel({
  workspaceId,
  fetcher = fetchPullRequests,
  now,
}: PullRequestsPanelProps) {
  const [state, setState] = useState<PrStateFilter>("open");
  const [activeRepo, setActiveRepo] = useState<string | null>(null);
  const [result, setResult] = useState<PullRequestListResult | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const requestRef = useRef(0);

  const load = useCallback(() => {
    if (!workspaceId) return;
    const request = ++requestRef.current;
    setLoading(true);
    setError(null);
    fetcher(workspaceId, state)
      .then((data) => {
        if (request !== requestRef.current) return;
        setResult(data);
        setActiveRepo((current) =>
          current && data.repos.some((r) => r.name === current) ? current : (data.repos[0]?.name ?? null)
        );
      })
      .catch((e: unknown) => {
        if (request !== requestRef.current) return;
        setError(e instanceof Error ? e.message : "Could not load pull requests");
      })
      .finally(() => {
        if (request === requestRef.current) setLoading(false);
      });
  }, [workspaceId, state, fetcher]);

  useEffect(() => {
    setResult(null);
    load();
  }, [load]);

  if (!workspaceId) {
    return (
      <p className="py-8 text-center text-sm text-muted-foreground">
        Select a workspace to see pull requests.
      </p>
    );
  }

  const repos = result?.repos ?? [];
  const current = repos.find((r) => r.name === activeRepo) ?? repos[0] ?? null;
  const emptyMessage = result?.empty_message || PR_EMPTY_MESSAGE;

  const onTabKeyDown = (event: React.KeyboardEvent, index: number) => {
    const last = repos.length - 1;
    const target =
      event.key === "ArrowRight" ? (index + 1) % repos.length
      : event.key === "ArrowLeft" ? (index - 1 + repos.length) % repos.length
      : event.key === "Home" ? 0
      : event.key === "End" ? last
      : null;
    if (target === null) return;
    event.preventDefault();
    setActiveRepo(repos[target].name);
    document.getElementById(`pr-tab-${repos[target].name}`)?.focus();
  };

  return (
    <section aria-label="Pull Requests" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="text-lg font-semibold">Pull Requests</h2>
        <div className="flex items-center gap-2">
          <div role="radiogroup" aria-label="Filter pull requests" className="inline-flex rounded-md border p-0.5">
            {FILTERS.map((f) => (
              <button
                key={f.id}
                type="button"
                role="radio"
                aria-checked={state === f.id}
                onClick={() => setState(f.id)}
                className={`min-h-9 rounded px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring ${
                  state === f.id ? "bg-primary text-primary-foreground" : "text-muted-foreground hover:text-foreground"
                }`}
              >
                {f.label}
              </button>
            ))}
          </div>
          <Button type="button" variant="outline" size="sm" onClick={load} aria-label="Refresh pull requests" className="min-h-9">
            <RefreshCw aria-hidden className={`h-4 w-4 ${loading ? "animate-spin" : ""}`} />
          </Button>
        </div>
      </div>

      {repos.length > 0 && (
        <div role="tablist" aria-label="Repositories" className="flex gap-1 overflow-x-auto border-b">
          {repos.map((repo, index) => {
            const selected = repo.name === current?.name;
            return (
              <button
                key={repo.name}
                id={`pr-tab-${repo.name}`}
                type="button"
                role="tab"
                aria-selected={selected}
                aria-controls="pr-tabpanel"
                tabIndex={selected ? 0 : -1}
                onClick={() => setActiveRepo(repo.name)}
                onKeyDown={(e) => onTabKeyDown(e, index)}
                className={`min-h-11 whitespace-nowrap border-b-2 px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring ${
                  selected ? "border-primary font-medium" : "border-transparent text-muted-foreground hover:text-foreground"
                }`}
              >
                {repo.name}
              </button>
            );
          })}
        </div>
      )}

      <div id="pr-tabpanel" role="tabpanel" aria-busy={loading} className="rounded-md border">
        {error ? (
          <div role="alert" className="flex flex-col items-center gap-3 p-8 text-center text-sm">
            <AlertTriangle aria-hidden className="h-6 w-6 text-destructive" />
            <span>Couldn&apos;t load pull requests.</span>
            <Button type="button" size="sm" variant="outline" onClick={load}>
              Retry
            </Button>
          </div>
        ) : loading && !result ? (
          <div className="flex flex-col gap-3 p-4" aria-label="Loading pull requests">
            {[0, 1, 2].map((i) => (
              <Skeleton key={i} className="h-12 w-full" />
            ))}
          </div>
        ) : !current || current.status === "unavailable" || current.prs.length === 0 ? (
          <div className="flex flex-col items-center gap-3 p-8 text-center text-sm text-muted-foreground">
            <GitPullRequest aria-hidden className="h-6 w-6" />
            <p>{emptyMessage}</p>
          </div>
        ) : (
          <ul>
            {current.prs.map((pr) => (
              <li key={pr.number}>
                <PrRow pr={pr} now={now} />
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  );
}
