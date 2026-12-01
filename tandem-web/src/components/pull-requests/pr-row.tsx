"use client";

import { Check, GitMerge, GitPullRequest, GitPullRequestClosed, GitPullRequestDraft, X } from "lucide-react";
import { formatPrWhen, type PullRequestItem } from "@/domain/models/pull-requests";

function StateIcon({ pr }: { pr: PullRequestItem }) {
  const common = "mt-0.5 h-5 w-5 shrink-0";
  if (pr.state === "merged") return <GitMerge aria-hidden className={`${common} text-purple-500`} />;
  if (pr.state === "closed") return <GitPullRequestClosed aria-hidden className={`${common} text-red-500`} />;
  if (pr.is_draft) return <GitPullRequestDraft aria-hidden className={`${common} text-muted-foreground`} />;
  return <GitPullRequest aria-hidden className={`${common} text-green-500`} />;
}

function ChecksBadge({ pr }: { pr: PullRequestItem }) {
  const { passed, total, failing, pending } = pr.checks;
  if (total === 0) return null;
  const tone = failing > 0 ? "text-red-500" : pending > 0 ? "text-yellow-500" : "text-green-500";
  const Icon = failing > 0 ? X : Check;
  return (
    <span
      className={`inline-flex items-center gap-0.5 underline decoration-dotted ${tone}`}
      aria-label={`${passed} of ${total} checks passed`}
    >
      <Icon aria-hidden className="h-3.5 w-3.5" />
      {passed}/{total}
    </span>
  );
}

function verbAndStamp(pr: PullRequestItem): [string, string | null] {
  if (pr.state === "merged") return ["merged", pr.merged_at ?? pr.created_at];
  if (pr.state === "closed") return ["closed", pr.closed_at ?? pr.created_at];
  return ["opened", pr.created_at];
}

export function PrRow({ pr, now }: { pr: PullRequestItem; now?: Date }) {
  const [verb, stamp] = verbAndStamp(pr);
  const when = formatPrWhen(stamp, now);
  const checksLabel =
    pr.checks.total > 0 ? `, ${pr.checks.passed} of ${pr.checks.total} checks passed` : "";
  return (
    <a
      href={pr.url}
      target="_blank"
      rel="noopener noreferrer"
      aria-label={`Pull request #${pr.number}: ${pr.title}, ${verb} by ${pr.author} ${when}${checksLabel} (opens in new tab)`}
      className="flex min-h-11 items-start gap-3 border-b px-3 py-3 transition-colors last:border-b-0 hover:bg-muted/40 focus-visible:bg-muted/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <StateIcon pr={pr} />
      <span className="flex min-w-0 flex-col gap-1">
        <span className="flex flex-wrap items-center gap-2 font-semibold leading-snug">
          <span className="break-words">{pr.title}</span>
          {pr.is_draft && pr.state === "open" && (
            <span className="rounded border px-1.5 text-xs font-normal text-muted-foreground">Draft</span>
          )}
        </span>
        <span className="flex flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground">
          <span>#{pr.number}</span>
          <span aria-hidden>·</span>
          <span>
            {pr.author} {verb} {when}
          </span>
          {pr.checks.total > 0 && (
            <>
              <span aria-hidden>·</span>
              <ChecksBadge pr={pr} />
            </>
          )}
        </span>
      </span>
    </a>
  );
}
