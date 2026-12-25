import { stat } from "node:fs/promises";
import { createSdkMcpServer, query, tool } from "@anthropic-ai/claude-agent-sdk";
import { z } from "zod";
import pkg from "../package.json" with { type: "json" };
import { agentEnv } from "./env.ts";
import { readLines } from "./lines.ts";
import { MAX_LINE_BYTES } from "./protocol.ts";
import { redact } from "./redact.ts";
import { type Deps, EXIT, type Emit, run } from "./run.ts";
import { DECISION_SEVERITIES, MAX_DECISION_PROMPT, MAX_OPTIONS, MIN_OPTIONS, decide } from "./tools.ts";

const VERSION_TIMEOUT_MS = 5000;

function decisionServer(emit: Emit, runId: string) {
  return createSdkMcpServer({
    name: "foundry",
    version: pkg.version,
    tools: [
      tool(
        "foundry_decision",
        "Ask the user to decide something you cannot decide safely (a destructive step, a critical choice, or a question you escalate). End your turn after calling it; the answer comes back as a new message.",
        {
          severity: z.enum(DECISION_SEVERITIES as [string, ...string[]]),
          prompt: z.string().min(1).max(MAX_DECISION_PROMPT),
          options: z.array(z.string().min(1)).min(MIN_OPTIONS).max(MAX_OPTIONS),
        },
        async (args) => decide(args, runId, emit),
      ),
    ],
  });
}

async function claudeVersion(path: string): Promise<string | null> {
  const child = Bun.spawn([path, "--version"], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "ignore",
    env: agentEnv(process.env),
  });
  const timer = setTimeout(() => child.kill(), VERSION_TIMEOUT_MS);
  try {
    const text = (await new Response(child.stdout).text()).trim();
    return (await child.exited) === 0 && text.length > 0 ? text.slice(0, 100) : null;
  } finally {
    clearTimeout(timer);
  }
}

async function fileExists(path: string): Promise<boolean> {
  try {
    return (await stat(path)).isFile();
  } catch {
    return false;
  }
}

/** What `tandem agent-setup` asks for: the locked packages load. */
export function selfCheck(): string {
  return JSON.stringify({
    type: "tandem_self_check",
    sdk_version: pkg.dependencies["@anthropic-ai/claude-agent-sdk"],
    bun_version: Bun.version,
  });
}

if (import.meta.main && process.argv.includes("--self-check")) {
  process.stdout.write(`${selfCheck()}\n`);
} else if (import.meta.main) {
  const deps: Deps = {
    query,
    decisionServer,
    lines: readLines(Bun.stdin.stream(), MAX_LINE_BYTES),
    write: (line) => process.stdout.write(`${line}\n`),
    stderr: (text) => process.stderr.write(text),
    env: process.env,
    platform: process.platform,
    fileExists,
    claudeVersion,
    sdkVersion: pkg.dependencies["@anthropic-ai/claude-agent-sdk"],
    onStop: (handler) => {
      process.once("SIGTERM", handler);
      process.once("SIGINT", handler);
    },
  };
  let code: number;
  try {
    code = await run(deps);
  } catch (error) {
    code = EXIT.failed;
    const text = redact(error instanceof Error ? error.message : String(error));
    deps.write(JSON.stringify({ type: "tandem_error", code: "internal", message: text }));
    deps.write(JSON.stringify({ type: "tandem_exit", run_id: null, code, reason: "failed" }));
  }
  await new Promise<void>((resolve) => process.stdout.write("", () => resolve()));
  process.exit(code);
}
