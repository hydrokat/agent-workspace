import type { Options, SDKMessage, SDKUserMessage } from "@anthropic-ai/claude-agent-sdk";
import type { Deps, QueryLike } from "../src/run.ts";

/** Lines pushed by a test, read by the sidecar as if from stdin. */
export class Channel implements AsyncIterator<string> {
  private queue: string[] = [];
  private waiting: ((r: IteratorResult<string>) => void) | null = null;
  private ended = false;

  push(line: string): void {
    if (this.waiting) {
      const resolve = this.waiting;
      this.waiting = null;
      resolve({ value: line, done: false });
    } else {
      this.queue.push(line);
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

  next(): Promise<IteratorResult<string>> {
    const line = this.queue.shift();
    if (line !== undefined) return Promise.resolve({ value: line, done: false });
    if (this.ended) return Promise.resolve({ value: undefined, done: true });
    return new Promise((resolve) => (this.waiting = resolve));
  }
}

export type Script = (ctx: FakeContext) => AsyncGenerator<SDKMessage, void>;

export interface FakeContext {
  options: Options;
  prompts: AsyncIterator<SDKUserMessage>;
  closed: Promise<void>;
  interrupted: () => boolean;
}

/** A stand-in for the SDK's `query()` that plays a script. */
export class FakeSdk {
  options: Options | null = null;
  interrupts = 0;
  closes = 0;
  private closeResolve: () => void = () => {};

  constructor(private script: Script) {}

  query = ({ prompt, options }: { prompt: AsyncIterable<SDKUserMessage>; options: Options }): QueryLike => {
    this.options = options;
    const closed = new Promise<void>((resolve) => (this.closeResolve = resolve));
    const generator = this.script({
      options,
      prompts: prompt[Symbol.asyncIterator](),
      closed,
      interrupted: () => this.interrupts > 0,
    });
    const sdk = this;
    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next: () => generator.next(),
      async interrupt() {
        sdk.interrupts += 1;
      },
      close() {
        sdk.closes += 1;
        sdk.closeResolve();
        void generator.return(undefined);
      },
    };
  };
}

export function result(overrides: Record<string, unknown> = {}): SDKMessage {
  return {
    type: "result",
    subtype: "success",
    is_error: false,
    result: "done",
    total_cost_usd: 0.01,
    session_id: "sess-1",
    ...overrides,
  } as unknown as SDKMessage;
}

export function assistant(text: string): SDKMessage {
  return {
    type: "assistant",
    message: { role: "assistant", content: [{ type: "text", text }] },
    parent_tool_use_id: null,
    session_id: "sess-1",
  } as unknown as SDKMessage;
}

export const CLAUDE = "/opt/claude/bin/claude";

export function request(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    protocol: 1,
    run_id: "run-1",
    role: "coder",
    prompt: "Implement t-001.",
    cwd: "/work/tree",
    model: "claude-sonnet-5-5",
    max_turns: 40,
    allowed_tools: ["Read", "Grep"],
    disallowed_tools: ["WebFetch"],
    write_roots: ["/work/tree"],
    claude_path: CLAUDE,
    ...overrides,
  });
}

export interface Harness {
  stdin: Channel;
  out: Record<string, unknown>[];
  stderr: string[];
  deps: Deps;
}

export function harness(sdk: FakeSdk, extra: Partial<Deps> = {}): Harness {
  const stdin = new Channel();
  const out: Record<string, unknown>[] = [];
  const stderr: string[] = [];
  const deps: Deps = {
    query: sdk.query,
    decisionServer: (emit) => ({ type: "sdk", name: "foundry", instance: { emit } }) as never,
    lines: stdin,
    write: (line) => out.push(JSON.parse(line) as Record<string, unknown>),
    stderr: (text) => stderr.push(text),
    env: { PATH: "/usr/bin", HOME: "/home/me", ANTHROPIC_API_KEY: "sk-ant-api03-test", GH_TOKEN: "ghp_secret" },
    platform: "darwin",
    fileExists: async (path) => path === CLAUDE,
    claudeVersion: async () => "2.1.400 (Claude Code)",
    sdkVersion: "0.3.355",
    ...extra,
  };
  return { stdin, out, stderr, deps };
}

export function types(out: Record<string, unknown>[]): unknown[] {
  return out.map((line) => line.type);
}

/** Waits until `check` passes, for events the sidecar handles asynchronously. */
export async function until(check: () => boolean, ms = 2000): Promise<void> {
  const started = Date.now();
  while (!check()) {
    if (Date.now() - started > ms) throw new Error("condition not met in time");
    await Bun.sleep(5);
  }
}
