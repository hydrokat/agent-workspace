import type {
  HookCallback,
  McpServerConfig,
  Options,
  SandboxSettings,
  SDKMessage,
  SDKUserMessage,
} from "@anthropic-ai/claude-agent-sdk";
import { agentEnv } from "./env.ts";
import { DECISION_TOOL, PermissionBroker } from "./policy.ts";
import {
  PROTOCOL_VERSION,
  RequestError,
  type RunRequest,
  type TandemLine,
  parseControlLine,
  parseRunRequest,
} from "./protocol.ts";
import { redact } from "./redact.ts";
import { FILE_WRITE_TOOLS, writeDenial } from "./writes.ts";

export const EXIT = { completed: 0, failed: 2, stopped: 3, invalid: 4 } as const;
export { DECISION_TOOL };
/** Only the host pushes and talks to the forge, whatever the role allows. */
export const BASELINE_DENIED_TOOLS = ["Bash(git push *)", "Bash(gh *)", "Bash(glab *)"];

export type QueryLike = AsyncIterable<SDKMessage> &
  AsyncIterator<SDKMessage, void> & {
    interrupt(): Promise<unknown>;
    close(): void;
  };

export type Emit = (line: TandemLine) => void;

export interface Deps {
  query: (args: { prompt: AsyncIterable<SDKUserMessage>; options: Options }) => QueryLike;
  decisionServer: (emit: Emit, runId: string) => McpServerConfig;
  lines: AsyncIterator<string>;
  write: (line: string) => void;
  stderr: (text: string) => void;
  env: Record<string, string | undefined>;
  platform: NodeJS.Platform;
  fileExists: (path: string) => Promise<boolean>;
  claudeVersion: (path: string) => Promise<string | null>;
  sdkVersion: string;
  onStop?: (handler: () => void) => void;
  permissionTimeoutMs?: number;
}

/** User messages for the SDK's streaming input, ended when the run ends. */
class Inbox implements AsyncIterable<SDKUserMessage> {
  private queue: SDKUserMessage[] = [];
  private waiting: ((result: IteratorResult<SDKUserMessage>) => void) | null = null;
  private ended = false;

  push(text: string): void {
    if (this.ended) return;
    const message: SDKUserMessage = {
      type: "user",
      message: { role: "user", content: text },
      parent_tool_use_id: null,
    };
    if (this.waiting) {
      const resolve = this.waiting;
      this.waiting = null;
      resolve({ value: message, done: false });
    } else {
      this.queue.push(message);
    }
  }

  end(): void {
    this.ended = true;
    if (this.waiting) {
      const resolve = this.waiting;
      this.waiting = null;
      resolve({ value: undefined, done: true });
    }
  }

  [Symbol.asyncIterator](): AsyncIterator<SDKUserMessage> {
    return {
      next: () => {
        const message = this.queue.shift();
        if (message) return Promise.resolve({ value: message, done: false });
        if (this.ended) return Promise.resolve({ value: undefined, done: true });
        return new Promise((resolve) => (this.waiting = resolve));
      },
    };
  }
}

function unique(items: string[]): string[] {
  return [...new Set(items)];
}

function contract(req: RunRequest): string {
  const writes =
    req.write_roots.length > 0 ? `File writes outside ${req.write_roots.join(", ")} are refused.` : "This run is read-only.";
  return [
    `You are the Foundry's ${req.role} agent for run ${req.run_id}.`,
    `- Work in ${req.cwd}. ${writes}`,
    "- Do not push, and do not open, update or merge pull requests: the Foundry does that after you finish.",
    "- When the user must decide something you cannot decide safely, call the foundry_decision tool, then end your turn.",
    "- When the run asks for structured output, finish with it.",
  ].join("\n");
}

export function sandboxFor(
  platform: NodeJS.Platform,
  writeRoots: readonly string[],
  unixSockets: readonly string[],
): SandboxSettings | undefined {
  if (platform !== "darwin" && platform !== "linux") return undefined;
  return {
    enabled: true,
    failIfUnavailable: true,
    allowUnsandboxedCommands: false,
    autoAllowBashIfSandboxed: false,
    filesystem: { allowWrite: [...writeRoots] },
    ...(unixSockets.length > 0 ? { network: { allowUnixSockets: [...unixSockets] } } : {}),
  };
}

function writeHook(req: RunRequest): HookCallback {
  return async (input) => {
    if (input.hook_event_name !== "PreToolUse") return {};
    const toolInput =
      typeof input.tool_input === "object" && input.tool_input !== null ? (input.tool_input as Record<string, unknown>) : {};
    const reason = writeDenial(input.tool_name, toolInput, req.write_roots, req.cwd);
    if (reason === null) return {};
    return {
      hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason },
    };
  };
}

export function buildOptions(req: RunRequest, deps: Deps, broker: PermissionBroker, emit: Emit): Options {
  const options: Options = {
    cwd: req.cwd,
    model: req.model,
    maxTurns: req.max_turns,
    allowedTools: unique([...req.allowed_tools, DECISION_TOOL]),
    disallowedTools: unique([...req.disallowed_tools, ...BASELINE_DENIED_TOOLS]),
    canUseTool: broker.canUseTool,
    permissionMode: req.permission_mode,
    settingSources: ["project"],
    systemPrompt: { type: "preset", preset: "claude_code", append: contract(req) },
    mcpServers: { foundry: deps.decisionServer(emit, req.run_id) },
    hooks: {
      PreToolUse: [
        { matcher: Object.keys(FILE_WRITE_TOOLS).join("|"), hooks: [writeHook(req)], onFailure: "block" },
        { hooks: [broker.reviewHook], onFailure: "block", timeout: 60 },
      ],
    },
    stderr: (data) => deps.stderr(data),
    env: agentEnv(deps.env),
    pathToClaudeCodeExecutable: req.claude_path,
  };
  if (req.resume !== null) options.resume = req.resume;
  if (req.output_schema !== null) options.outputFormat = { type: "json_schema", schema: req.output_schema };
  const sandbox = sandboxFor(deps.platform, req.write_roots, req.unix_sockets);
  if (sandbox) options.sandbox = sandbox;
  return options;
}

function message(error: unknown): string {
  return redact(error instanceof Error ? error.message : String(error));
}

/** Runs one request to the end and returns the exit code. */
export async function run(deps: Deps): Promise<number> {
  const emit = (line: TandemLine | SDKMessage): void => deps.write(JSON.stringify(line));
  const fail = (code: string, text: string): void => emit({ type: "tandem_error", code, message: text });
  const exit = (runId: string | null, code: number, reason: string): number => {
    emit({ type: "tandem_exit", run_id: runId, code, reason });
    return code;
  };

  const first = await deps.lines.next();
  if (first.done) {
    fail("invalid_request", "no run request was sent");
    return exit(null, EXIT.invalid, "invalid_request");
  }
  let req: RunRequest;
  try {
    req = parseRunRequest(first.value);
  } catch (error) {
    if (!(error instanceof RequestError)) throw error;
    fail("invalid_request", error.message);
    return exit(null, EXIT.invalid, "invalid_request");
  }
  if (!(await deps.fileExists(req.claude_path))) {
    fail("claude_not_found", `Claude Code was not found at ${req.claude_path}`);
    return exit(req.run_id, EXIT.invalid, "invalid_request");
  }

  const broker = new PermissionBroker(emit, deps.permissionTimeoutMs);
  const inbox = new Inbox();
  inbox.push(req.prompt);
  const claudeVersion = await deps.claudeVersion(req.claude_path).catch(() => null);
  const query = deps.query({ prompt: inbox, options: buildOptions(req, deps, broker, emit) });
  emit({
    type: "tandem_ready",
    protocol: PROTOCOL_VERSION,
    run_id: req.run_id,
    sdk_version: deps.sdkVersion,
    claude_code_version: claudeVersion,
  });

  let stopped = false;
  let interrupted = false;
  let finished = false;
  const stop = (): void => {
    if (stopped || finished) return;
    stopped = true;
    broker.denyAll("the run is stopping");
    inbox.end();
    query.close();
  };
  deps.onStop?.(stop);

  void (async () => {
    for (;;) {
      let next: IteratorResult<string>;
      try {
        next = await deps.lines.next();
      } catch {
        break;
      }
      if (next.done || finished) break;
      let line;
      try {
        line = parseControlLine(next.value);
      } catch (error) {
        fail("invalid_control", message(error));
        continue;
      }
      switch (line.type) {
        case "interrupt":
          interrupted = true;
          await query.interrupt().catch((error: unknown) => fail("interrupt_failed", message(error)));
          break;
        case "close":
          stop();
          break;
        case "permission_reply":
          if (!broker.reply(line)) fail("unknown_request", `no open permission request ${line.request_id}`);
          break;
        case "user_message":
          inbox.push(line.text);
          break;
      }
    }
    stop();
  })();

  let last: SDKMessage | null = null;
  let failure: unknown = null;
  try {
    for await (const sdkMessage of query) {
      emit(sdkMessage);
      if (sdkMessage.type === "result") {
        last = sdkMessage;
        inbox.end();
      }
    }
  } catch (error) {
    if (!stopped) failure = error;
  }
  finished = true;
  broker.denyAll("the run has ended");
  inbox.end();

  if (failure !== null) {
    fail("sdk_error", message(failure));
    return exit(req.run_id, EXIT.failed, "failed");
  }
  const succeeded = last?.type === "result" && last.subtype === "success" && !last.is_error;
  if (succeeded) return exit(req.run_id, EXIT.completed, "completed");
  if (stopped || interrupted) return exit(req.run_id, EXIT.stopped, "stopped");
  return exit(req.run_id, EXIT.failed, "failed");
}
