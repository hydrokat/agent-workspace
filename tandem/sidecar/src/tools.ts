import type { DecisionSeverity, TandemLine } from "./protocol.ts";

export const DECISION_SEVERITIES: readonly DecisionSeverity[] = ["CRITICAL", "DESTRUCTIVE", "ESCALATED"];
export const MAX_DECISION_OPTIONS_BYTES = 8 * 1024;
export const MAX_DECISION_PROMPT = 4000;
export const MIN_OPTIONS = 2;
export const MAX_OPTIONS = 8;

export interface ToolReply {
  [key: string]: unknown;
  content: { type: "text"; text: string }[];
  isError?: true;
}

function refuse(text: string): ToolReply {
  return { content: [{ type: "text", text }], isError: true };
}

/**
 * The `foundry_decision` tool: the agent asks the user to decide something it
 * cannot decide safely. The question goes to the host, and the agent ends its
 * turn; the answer comes back as a new user message.
 */
export function decide(args: Record<string, unknown>, runId: string, emit: (line: TandemLine) => void): ToolReply {
  const { severity, prompt, options } = args;
  if (typeof severity !== "string" || !(DECISION_SEVERITIES as readonly string[]).includes(severity)) {
    return refuse(`severity must be one of ${DECISION_SEVERITIES.join(", ")}`);
  }
  if (typeof prompt !== "string" || prompt.trim().length === 0 || prompt.length > MAX_DECISION_PROMPT) {
    return refuse(`prompt must be a question of at most ${MAX_DECISION_PROMPT} characters`);
  }
  if (
    !Array.isArray(options) ||
    options.length < MIN_OPTIONS ||
    options.length > MAX_OPTIONS ||
    !options.every((option) => typeof option === "string" && option.trim().length > 0)
  ) {
    return refuse(`options must be ${MIN_OPTIONS} to ${MAX_OPTIONS} answers`);
  }
  if (new TextEncoder().encode(JSON.stringify(options)).length > MAX_DECISION_OPTIONS_BYTES) {
    return refuse("the options are larger than 8 KiB");
  }
  emit({ type: "tandem_decision", run_id: runId, severity: severity as DecisionSeverity, prompt, options });
  return {
    content: [{ type: "text", text: "The question was sent to the user. End your turn now: the answer comes back as a new message." }],
  };
}
