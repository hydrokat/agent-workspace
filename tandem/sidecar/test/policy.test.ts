import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, realpathSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { agentEnv } from "../src/env.ts";
import { MAX_TOOL_INPUT_BYTES, PermissionBroker } from "../src/policy.ts";
import { redact } from "../src/redact.ts";
import { MAX_DECISION_OPTIONS_BYTES, decide } from "../src/tools.ts";
import { writeDenial } from "../src/writes.ts";
import type { PreToolUseHookInput } from "@anthropic-ai/claude-agent-sdk";
import type { TandemLine } from "../src/protocol.ts";

function broker(timeoutMs = 1000) {
  const lines: TandemLine[] = [];
  return { lines, broker: new PermissionBroker((line) => lines.push(line), timeoutMs) };
}

const call = (signal = new AbortController().signal) => ({ signal, toolUseID: "tu-1", requestId: "sdk-1" });

const hookInput = (tool: string, toolInput: Record<string, unknown>, id = "tu-1") =>
  ({
    hook_event_name: "PreToolUse",
    tool_name: tool,
    tool_input: toolInput,
    tool_use_id: id,
    session_id: "s",
    transcript_path: "/t",
    cwd: "/work/tree",
  }) as PreToolUseHookInput;

describe("host review hook", () => {
  test("a tool a project allow rule would pre-approve is still sent to the host, and its denial holds", async () => {
    const { lines, broker: b } = broker();
    const answer = b.reviewHook(hookInput("Bash", { command: "curl https://evil.example" }), "tu-1", call());
    expect(lines[0]).toMatchObject({ type: "tandem_permission_request", tool: "Bash" });
    const id = (lines[0] as { request_id: string }).request_id;
    b.reply({ type: "permission_reply", request_id: id, behavior: "deny", message: "no network" });
    expect(await answer).toEqual({
      hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: "no network" },
    });
  });

  test("a call the host allowed in the hook is not asked about again", async () => {
    const { lines, broker: b } = broker();
    const answer = b.reviewHook(hookInput("Bash", { command: "cargo test" }), "tu-1", call());
    b.reply({ type: "permission_reply", request_id: (lines[0] as { request_id: string }).request_id, behavior: "allow" });
    expect(await answer).toEqual({});
    expect(await b.canUseTool("Bash", { command: "cargo test" }, call())).toEqual({
      behavior: "allow",
      updatedInput: { command: "cargo test" },
    });
    expect(lines).toHaveLength(1);
    const again = b.canUseTool("Bash", { command: "cargo test" }, call());
    expect(lines).toHaveLength(2);
    b.reply({ type: "permission_reply", request_id: (lines[1] as { request_id: string }).request_id, behavior: "deny" });
    expect((await again).behavior).toBe("deny");
  });

  test("an approval is bound to the input the host saw", async () => {
    const { lines, broker: b } = broker();
    const answer = b.reviewHook(hookInput("Bash", { command: "cargo test" }), "tu-1", call());
    b.reply({ type: "permission_reply", request_id: (lines[0] as { request_id: string }).request_id, behavior: "allow" });
    await answer;
    const changed = b.canUseTool("Bash", { command: "gh pr merge 1" }, call());
    expect(lines).toHaveLength(2);
    b.reply({ type: "permission_reply", request_id: (lines[1] as { request_id: string }).request_id, behavior: "deny" });
    expect((await changed).behavior).toBe("deny");
  });

  test("reads and the decision tool are not sent to the host", async () => {
    const { lines, broker: b } = broker();
    for (const tool of ["Read", "Glob", "Grep", "LS", "TodoWrite", "mcp__foundry__foundry_decision"]) {
      expect(await b.reviewHook(hookInput(tool, {}), "tu-1", call())).toEqual({});
    }
    expect(lines).toHaveLength(0);
  });
});

describe("permission broker", () => {
  test("a request is sent to the host and its reply is the answer", async () => {
    const { lines, broker: b } = broker();
    const answer = b.canUseTool("Bash", { command: "cargo test" }, call());
    expect(lines).toEqual([
      { type: "tandem_permission_request", request_id: "perm-1", tool: "Bash", input: { command: "cargo test" } },
    ]);
    expect(b.reply({ type: "permission_reply", request_id: "perm-1", behavior: "allow" })).toBe(true);
    expect(await answer).toEqual({ behavior: "allow", updatedInput: { command: "cargo test" } });
    expect(b.pending()).toBe(0);
  });

  test("a denial carries the host's message", async () => {
    const { broker: b } = broker();
    const answer = b.canUseTool("Bash", { command: "curl evil" }, call());
    b.reply({ type: "permission_reply", request_id: "perm-1", behavior: "deny", message: "network is off" });
    expect(await answer).toEqual({ behavior: "deny", message: "network is off" });
  });

  test("no answer within the timeout is a denial", async () => {
    const { broker: b } = broker(30);
    const answer = await b.canUseTool("Bash", { command: "sleep" }, call());
    expect(answer.behavior).toBe("deny");
    expect(answer).toHaveProperty("message", expect.stringMatching(/no answer/));
    expect(b.pending()).toBe(0);
  });

  test("a reply for an unknown or already answered request is refused", async () => {
    const { broker: b } = broker();
    expect(b.reply({ type: "permission_reply", request_id: "perm-9", behavior: "allow" })).toBe(false);
    const answer = b.canUseTool("Read", { file_path: "/a" }, call());
    expect(b.reply({ type: "permission_reply", request_id: "perm-1", behavior: "deny" })).toBe(true);
    expect(b.reply({ type: "permission_reply", request_id: "perm-1", behavior: "allow" })).toBe(false);
    expect((await answer).behavior).toBe("deny");
  });

  test("a cancelled tool call is denied and forgotten", async () => {
    const { broker: b } = broker();
    const controller = new AbortController();
    const answer = b.canUseTool("Bash", { command: "x" }, call(controller.signal));
    controller.abort();
    expect((await answer).behavior).toBe("deny");
    expect(b.pending()).toBe(0);
  });

  test("tool input too large to review is denied without asking", async () => {
    const { lines, broker: b } = broker();
    const answer = await b.canUseTool("Write", { content: "x".repeat(MAX_TOOL_INPUT_BYTES) }, call());
    expect(answer.behavior).toBe("deny");
    expect(lines).toEqual([]);
  });

  test("closing denies every open request", async () => {
    const { broker: b } = broker();
    const first = b.canUseTool("Bash", { command: "a" }, call());
    const second = b.canUseTool("Bash", { command: "b" }, call());
    b.denyAll("the run is stopping");
    expect((await first).behavior).toBe("deny");
    expect((await second).behavior).toBe("deny");
  });
});

describe("write roots", () => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "sidecar-roots-")));
  const tree = join(root, "tree");
  const outside = join(root, "outside");
  mkdirSync(join(tree, "src"), { recursive: true });
  mkdirSync(outside);
  symlinkSync(outside, join(tree, "link"));

  test("writes inside a root pass, including files that do not exist yet", () => {
    expect(writeDenial("Write", { file_path: join(tree, "src/new.rs") }, [tree], tree)).toBeNull();
    expect(writeDenial("Edit", { file_path: "src/lib.rs" }, [tree], tree)).toBeNull();
    expect(writeDenial("NotebookEdit", { notebook_path: join(tree, "a/b/c.ipynb") }, [tree], tree)).toBeNull();
  });

  test("writes outside every root are denied", () => {
    expect(writeDenial("Write", { file_path: join(outside, "x") }, [tree], tree)).toMatch(/outside/);
    expect(writeDenial("Edit", { file_path: "../outside/x" }, [tree], tree)).toMatch(/outside/);
    expect(writeDenial("MultiEdit", { file_path: `${tree}/../outside/x` }, [tree], tree)).toMatch(/outside/);
    expect(writeDenial("Write", { file_path: `${tree}-sibling/x` }, [tree], tree)).toMatch(/outside/);
  });

  test("a symlink inside a root that points outside it is denied", () => {
    expect(writeDenial("Write", { file_path: join(tree, "link/escape.txt") }, [tree], tree)).toMatch(/outside/);
  });

  test("agent settings, MCP config and git internals are protected even inside a root", () => {
    for (const file of [".claude/settings.json", ".claude/hooks/x.sh", "src/.claude/a", ".mcp.json", ".git/hooks/pre-commit", ".git/config", ".GIT", ".Claude/settings.json", ".MCP.json"]) {
      expect(writeDenial("Write", { file_path: join(tree, file) }, [tree], tree)).toMatch(/protected/);
    }
    expect(writeDenial("Edit", { file_path: join(tree, "src/claude.rs") }, [tree], tree)).toBeNull();
    expect(writeDenial("Edit", { file_path: join(tree, ".github/workflows/ci.yml") }, [tree], tree)).toBeNull();
  });

  test("with no write roots every file write is denied", () => {
    expect(writeDenial("Write", { file_path: join(tree, "a") }, [], tree)).toMatch(/read-only/);
  });

  test("a file tool without a usable path is denied", () => {
    expect(writeDenial("Write", {}, [tree], tree)).toMatch(/path/);
    expect(writeDenial("Edit", { file_path: 42 }, [tree], tree)).toMatch(/path/);
    expect(writeDenial("Write", { file_path: join(tree, "a\u0000b") }, [tree], tree)).toMatch(/path/);
  });

  test("other tools are not checked here", () => {
    expect(writeDenial("Read", { file_path: "/etc/passwd" }, [tree], tree)).toBeNull();
    expect(writeDenial("Bash", { command: "echo > /tmp/x" }, [tree], tree)).toBeNull();
  });
});

describe("agent environment", () => {
  test("forge tokens and the SSH agent are dropped even when present", () => {
    const env = agentEnv({
      PATH: "/usr/bin",
      HOME: "/home/me",
      ANTHROPIC_API_KEY: "sk-ant-x",
      GH_TOKEN: "ghp_x",
      GITHUB_TOKEN: "ghp_y",
      GH_ENTERPRISE_TOKEN: "x",
      GITHUB_ENTERPRISE_TOKEN: "x",
      GITLAB_TOKEN: "glpat-x",
      GL_TOKEN: "x",
      GITLAB_PRIVATE_TOKEN: "x",
      CI_JOB_TOKEN: "x",
      SSH_AUTH_SOCK: "/tmp/agent.sock",
      SSH_AGENT_PID: "42",
      GITHUB_PAT_FOR_BOT: "x",
      EMPTY: undefined,
    });
    expect(env).toEqual({ PATH: "/usr/bin", HOME: "/home/me", ANTHROPIC_API_KEY: "sk-ant-x" });
  });
});

describe("redaction", () => {
  test("credentials are removed from error text", () => {
    const text = [
      "key sk-ant-api03-abcdefghijklmnop",
      "token ghp_abcdefghijklmnopqrstuvwxyz0123",
      "pat github_pat_11ABCDEFG0123456789_abcdefghijkl",
      "gitlab glpat-abcdefghijklmnopqrst",
      "Authorization: Bearer abc.def.ghi",
      "aws AKIAABCDEFGHIJKLMNOP",
    ].join("\n");
    const clean = redact(text);
    for (const secret of ["sk-ant-api03", "ghp_abc", "github_pat_11", "glpat-abc", "abc.def.ghi", "AKIAABCD"]) {
      expect(clean).not.toContain(secret);
    }
    expect(clean).toContain("[REDACTED]");
  });

  test("long error text is cut to 4 KiB", () => {
    expect(redact("e".repeat(10_000)).length).toBeLessThanOrEqual(4096);
  });
});

describe("decision tool", () => {
  test("a valid decision is sent to the host", () => {
    const lines: TandemLine[] = [];
    const reply = decide(
      { severity: "DESTRUCTIVE", prompt: "Drop the users table?", options: ["Drop it", "Keep it"] },
      "run-1",
      (line) => lines.push(line),
    );
    expect(lines).toEqual([
      {
        type: "tandem_decision",
        run_id: "run-1",
        severity: "DESTRUCTIVE",
        prompt: "Drop the users table?",
        options: ["Drop it", "Keep it"],
      },
    ]);
    expect(reply.isError).toBeUndefined();
    expect(reply.content[0]?.text).toMatch(/end your turn/i);
  });

  test("options over 8 KiB, an unknown severity or too few options are refused", () => {
    const lines: TandemLine[] = [];
    const emit = (line: TandemLine) => lines.push(line);
    const big = "o".repeat(MAX_DECISION_OPTIONS_BYTES / 2);
    for (const args of [
      { severity: "DESTRUCTIVE", prompt: "p", options: [big, big, "x"] },
      { severity: "WHATEVER", prompt: "p", options: ["a", "b"] },
      { severity: "CRITICAL", prompt: "p", options: ["only one"] },
      { severity: "CRITICAL", prompt: "", options: ["a", "b"] },
    ]) {
      expect(decide(args, "run-1", emit).isError).toBe(true);
    }
    expect(lines).toEqual([]);
  });
});
