export const PR_EMPTY_MESSAGE =
  "Your repository does not have PRs or your CLI is not yet configured.";

export type PrStateFilter = "open" | "closed";
export type PrState = "open" | "closed" | "merged";
export type VcsProvider = "github" | "gitlab";
export type RepoPrStatus = "ok" | "unavailable";

export interface PrChecks {
  passed: number;
  total: number;
  failing: number;
  pending: number;
}

export interface PullRequestItem {
  number: number;
  title: string;
  author: string;
  state: PrState;
  is_draft: boolean;
  url: string;
  created_at: string;
  closed_at: string | null;
  merged_at: string | null;
  checks: PrChecks;
  provider: VcsProvider;
}

export interface RepoPullRequests {
  name: string;
  status: RepoPrStatus;
  reason: string | null;
  prs: PullRequestItem[];
}

export interface PullRequestListResult {
  schema: 1;
  state: PrStateFilter;
  empty_message: string;
  repos: RepoPullRequests[];
}

export type PullRequestsErrorCode =
  | "invalid_input"
  | "not_found"
  | "timeout"
  | "internal_error";

export class PullRequestsError extends Error {
  constructor(
    public readonly code: PullRequestsErrorCode,
    message: string
  ) {
    super(message);
    this.name = "PullRequestsError";
  }
}

export function parseStateFilter(value: string | null): PrStateFilter | null {
  if (value === null) return "open";
  return value === "open" || value === "closed" ? value : null;
}

/**
 * True only for `https://<host>/<owner>/<repo>/pull/<number>` (GitHub) or
 * `https://<host>/<group...>/<repo>/-/merge_requests/<iid>` (GitLab) without
 * credentials, query, or fragment. Hosts are validated by the core service.
 */
export function isSafePrUrl(url: unknown): url is string {
  if (typeof url !== "string") return false;
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return false;
  }
  return (
    parsed.protocol === "https:" &&
    parsed.username === "" &&
    parsed.password === "" &&
    parsed.search === "" &&
    parsed.hash === "" &&
    (/^\/[^/]+\/[^/]+\/pull\/\d+\/?$/.test(parsed.pathname) ||
      /^\/(?:[^/]+\/){2,}-\/merge_requests\/\d+\/?$/.test(parsed.pathname))
  );
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseItem(raw: unknown): PullRequestItem | null {
  if (!isRecord(raw)) return null;
  const checks = isRecord(raw.checks) ? raw.checks : {};
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : 0);
  if (
    typeof raw.number !== "number" ||
    typeof raw.title !== "string" ||
    !["open", "closed", "merged"].includes(String(raw.state)) ||
    !isSafePrUrl(raw.url)
  ) {
    return null;
  }
  return {
    number: raw.number,
    title: raw.title,
    author: typeof raw.author === "string" ? raw.author : "",
    state: raw.state as PrState,
    is_draft: raw.is_draft === true,
    url: raw.url,
    created_at: typeof raw.created_at === "string" ? raw.created_at : "",
    closed_at: typeof raw.closed_at === "string" ? raw.closed_at : null,
    merged_at: typeof raw.merged_at === "string" ? raw.merged_at : null,
    provider: raw.provider === "gitlab" ? "gitlab" : "github",
    checks: {
      passed: num(checks.passed),
      total: num(checks.total),
      failing: num(checks.failing),
      pending: num(checks.pending),
    },
  };
}

export function parsePullRequestList(raw: unknown): PullRequestListResult {
  if (!isRecord(raw) || raw.schema !== 1 || !Array.isArray(raw.repos)) {
    throw new PullRequestsError("internal_error", "Unexpected pull request data");
  }
  const repos: RepoPullRequests[] = raw.repos.flatMap((r): RepoPullRequests[] => {
    if (!isRecord(r) || typeof r.name !== "string") return [];
    const prs = Array.isArray(r.prs)
      ? r.prs.map(parseItem).filter((p): p is PullRequestItem => p !== null)
      : [];
    return [
      {
        name: r.name,
        status: r.status === "ok" ? "ok" : "unavailable",
        reason: typeof r.reason === "string" ? r.reason : null,
        prs,
      },
    ];
  });
  return {
    schema: 1,
    state: raw.state === "closed" ? "closed" : "open",
    empty_message: typeof raw.empty_message === "string" ? raw.empty_message : PR_EMPTY_MESSAGE,
    repos,
  };
}

export function formatPrWhen(timestamp: string | null, now: Date = new Date()): string {
  if (!timestamp) return "";
  const then = new Date(timestamp);
  if (Number.isNaN(then.getTime())) return "";
  const minutes = Math.floor((now.getTime() - then.getTime()) / 60_000);
  const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"} ago`;
  if (minutes < 1) return "just now";
  if (minutes < 60) return plural(minutes, "minute");
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return plural(hours, "hour");
  const days = Math.floor(hours / 24);
  if (days < 7) return plural(days, "day");
  if (days < 30) return plural(Math.floor(days / 7), "week");
  const month = then.toLocaleString("en-US", { month: "short", timeZone: "UTC" });
  const base = `on ${month} ${then.getUTCDate()}`;
  return then.getUTCFullYear() === now.getUTCFullYear()
    ? base
    : `${base}, ${then.getUTCFullYear()}`;
}
