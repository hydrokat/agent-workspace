import { AlertTriangle } from "lucide-react";

export function FactoryDeprecationBanner() {
  return (
    <p
      role="note"
      className="flex items-start gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-200"
    >
      <AlertTriangle aria-hidden="true" className="mt-0.5 h-3.5 w-3.5 shrink-0" />
      <span data-variant="full" className="hidden sm:inline">
        Factory Mode is deprecated. The Foundry (./run.sh foundry) will replace it. It keeps working until then.
      </span>
      <span data-variant="short" className="sm:hidden">
        Factory Mode is deprecated. See ./run.sh foundry.
      </span>
    </p>
  );
}
