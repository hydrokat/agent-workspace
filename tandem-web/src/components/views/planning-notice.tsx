import { AlertTriangle } from "lucide-react";

export function PlanningNotice({ notice }: { notice?: string }) {
  if (!notice) return null;
  return (
    <div
      role="status"
      className="flex items-start gap-2 rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-foreground"
    >
      <AlertTriangle aria-hidden="true" className="h-4 w-4 shrink-0 text-amber-500" />
      <span>{notice}</span>
    </div>
  );
}
