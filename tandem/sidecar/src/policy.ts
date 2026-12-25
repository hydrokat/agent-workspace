import type { HookCallback, HookJSONOutput, PermissionResult } from "@anthropic-ai/claude-agent-sdk";
import type { PermissionReply, TandemLine } from "./protocol.ts";

export const PERMISSION_TIMEOUT_MS = 30_000;
export const MAX_TOOL_INPUT_BYTES = 64 * 1024;
/** The tool an agent calls to hand a decision to the user. */
export const DECISION_TOOL = "mcp__foundry__foundry_decision";
/** Tools that only read, which the host does not review. */
export const READ_ONLY_TOOLS: readonly string[] = ["Read", "Glob", "Grep", "LS", "TodoWrite", DECISION_TOOL];

interface Pending {
  resolve: (result: PermissionResult) => void;
  input: Record<string, unknown>;
  timer: ReturnType<typeof setTimeout>;
}

interface CallOptions {
  signal: AbortSignal;
  toolUseID?: string;
}

/**
 * Sends each tool call that falls through the SDK's rules to the host, which
 * answers it from the role policy. Every request ends in an answer: the host's,
 * a denial after the timeout, or a denial when the call is cancelled or the run
 * stops. The SDK blocks forever on a request that is never answered.
 */
export class PermissionBroker {
  private pendingById = new Map<string, Pending>();
  /** Tool calls the host allowed from the hook, by tool use id, with the input it saw. */
  private allowedByHook = new Map<string, string>();
  private next = 0;

  constructor(
    private readonly emit: (line: TandemLine) => void,
    private readonly timeoutMs: number = PERMISSION_TIMEOUT_MS,
  ) {}

  canUseTool = (toolName: string, input: Record<string, unknown>, options: CallOptions): Promise<PermissionResult> => {
    const seen = options.toolUseID === undefined ? undefined : this.allowedByHook.get(options.toolUseID);
    if (options.toolUseID !== undefined) this.allowedByHook.delete(options.toolUseID);
    if (seen !== undefined && seen === JSON.stringify([toolName, input])) {
      return Promise.resolve({ behavior: "allow", updatedInput: input });
    }
    return this.ask(toolName, input, options.signal);
  };

  /**
   * A `PreToolUse` hook that sends every tool call except reads to the host.
   * Hooks run before allow rules, so the target repository's
   * `.claude/settings.json` cannot pre-approve a call past the role policy.
   */
  reviewHook: HookCallback = async (input, toolUseID, options): Promise<HookJSONOutput> => {
    if (input.hook_event_name !== "PreToolUse" || READ_ONLY_TOOLS.includes(input.tool_name)) return {};
    const toolInput =
      typeof input.tool_input === "object" && input.tool_input !== null ? (input.tool_input as Record<string, unknown>) : {};
    const answer = await this.ask(input.tool_name, toolInput, options.signal);
    if (answer.behavior === "allow") {
      if (toolUseID !== undefined) this.allowedByHook.set(toolUseID, JSON.stringify([input.tool_name, toolInput]));
      return {};
    }
    return {
      hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: answer.message },
    };
  };

  private ask(toolName: string, input: Record<string, unknown>, signal: AbortSignal): Promise<PermissionResult> {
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
      signal.addEventListener(
        "abort",
        () => this.settle(requestId, { behavior: "deny", message: "the tool call was cancelled" }),
        { once: true },
      );
      this.emit({ type: "tandem_permission_request", request_id: requestId, tool: toolName, input });
    });
  }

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
