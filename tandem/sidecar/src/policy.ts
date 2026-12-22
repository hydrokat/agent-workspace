import type { PermissionResult } from "@anthropic-ai/claude-agent-sdk";
import type { PermissionReply, TandemLine } from "./protocol.ts";

export const PERMISSION_TIMEOUT_MS = 30_000;
export const MAX_TOOL_INPUT_BYTES = 64 * 1024;

interface Pending {
  resolve: (result: PermissionResult) => void;
  input: Record<string, unknown>;
  timer: ReturnType<typeof setTimeout>;
}

interface CallOptions {
  signal: AbortSignal;
}

/**
 * Sends each tool call that falls through the SDK's rules to the host, which
 * answers it from the role policy. Every request ends in an answer: the host's,
 * a denial after the timeout, or a denial when the call is cancelled or the run
 * stops. The SDK blocks forever on a request that is never answered.
 */
export class PermissionBroker {
  private pendingById = new Map<string, Pending>();
  private next = 0;

  constructor(
    private readonly emit: (line: TandemLine) => void,
    private readonly timeoutMs: number = PERMISSION_TIMEOUT_MS,
  ) {}

  canUseTool = (toolName: string, input: Record<string, unknown>, options: CallOptions): Promise<PermissionResult> => {
    if (new TextEncoder().encode(JSON.stringify(input)).length > MAX_TOOL_INPUT_BYTES) {
      return Promise.resolve({ behavior: "deny", message: "the tool input is too large to review" });
    }
    this.next += 1;
    const requestId = `perm-${this.next}`;
    return new Promise((resolve) => {
      const timer = setTimeout(
        () => this.settle(requestId, { behavior: "deny", message: "no answer from the Foundry in time" }),
        this.timeoutMs,
      );
      this.pendingById.set(requestId, { resolve, input, timer });
      options.signal.addEventListener(
        "abort",
        () => this.settle(requestId, { behavior: "deny", message: "the tool call was cancelled" }),
        { once: true },
      );
      this.emit({ type: "tandem_permission_request", request_id: requestId, tool: toolName, input });
    });
  };

  /** Answers a request; `false` when no such request is open. */
  reply(reply: PermissionReply): boolean {
    const pending = this.pendingById.get(reply.request_id);
    if (!pending) return false;
    return this.settle(
      reply.request_id,
      reply.behavior === "allow"
        ? { behavior: "allow", updatedInput: pending.input }
        : { behavior: "deny", message: reply.message ?? "denied by the Foundry" },
    );
  }

  denyAll(reason: string): void {
    for (const id of [...this.pendingById.keys()]) this.settle(id, { behavior: "deny", message: reason });
  }

  pending(): number {
    return this.pendingById.size;
  }

  private settle(requestId: string, result: PermissionResult): boolean {
    const pending = this.pendingById.get(requestId);
    if (!pending) return false;
    this.pendingById.delete(requestId);
    clearTimeout(pending.timer);
    pending.resolve(result);
    return true;
  }
}
