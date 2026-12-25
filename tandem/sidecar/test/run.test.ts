import { describe, expect, test } from "bun:test";
import type { HookCallbackMatcher, PreToolUseHookInput, SDKMessage } from "@anthropic-ai/claude-agent-sdk";
import { BASELINE_DENIED_TOOLS, DECISION_TOOL, EXIT, run } from "../src/run.ts";
import { CLAUDE, FakeSdk, assistant, harness, request, result, types, until } from "./helpers.ts";

async function* once(...messages: SDKMessage[]): AsyncGenerator<SDKMessage, void> {
  for (const message of messages) yield message;
}

describe("a run", () => {
  test("each SDK message is one JSON line, unchanged, between ready and exit", async () => {
    const messages = [assistant("working"), result()];
    const sdk = new FakeSdk(() => once(...messages));
    const h = harness(sdk);
    h.stdin.push(request());
    expect(await run(h.deps)).toBe(EXIT.completed);
    expect(types(h.out)).toEqual(["tandem_ready", "assistant", "result", "tandem_exit"]);
    expect(h.out[1]).toEqual(messages[0] as unknown as Record<string, unknown>);
    expect(h.out[2]).toEqual(messages[1] as unknown as Record<string, unknown>);
    expect(h.out[0]).toEqual({
      type: "tandem_ready",
      protocol: 1,
      run_id: "run-1",
      sdk_version: "0.3.355",
      claude_code_version: "2.1.400 (Claude Code)",
    });
    expect(h.out[3]).toEqual({ type: "tandem_exit", run_id: "run-1", code: 0, reason: "completed" });
  });

  test("the prompt is the first streamed user message", async () => {
    let first: unknown;
    const sdk = new FakeSdk(async function* (ctx) {
      first = (await ctx.prompts.next()).value;
      yield result();
    });
    const h = harness(sdk);
    h.stdin.push(request());
    await run(h.deps);
    expect(first).toEqual({
      type: "user",
      message: { role: "user", content: "Implement t-001." },
      parent_tool_use_id: null,
    });
  });

  test("a failed result is exit 2, and so is a run that ends with no result", async () => {
    for (const messages of [[result({ subtype: "error_max_turns", is_error: true })], [result({ is_error: true })], []]) {
      const h = harness(new FakeSdk(() => once(...messages)));
      h.stdin.push(request());
      expect(await run(h.deps)).toBe(EXIT.failed);
      expect(h.out.at(-1)).toMatchObject({ type: "tandem_exit", code: 2, reason: "failed" });
    }
  });

  test("an SDK error is reported redacted and is exit 2", async () => {
    const sdk = new FakeSdk(async function* () {
      yield assistant("start");
      throw new Error("API rejected key sk-ant-api03-abcdefghijklmnopqrstuv");
    });
    const h = harness(sdk);
    h.stdin.push(request());
    expect(await run(h.deps)).toBe(EXIT.failed);
    const error = h.out.find((line) => line.type === "tandem_error");
    expect(error).toMatchObject({ code: "sdk_error" });
    expect(JSON.stringify(error)).not.toContain("sk-ant-api03");
  });

  test("an invalid request is exit 4 with a reason, and the SDK is never started", async () => {
    for (const line of [request({ permission_mode: "bypassPermissions" }), request({ extra: 1 }), "{"]) {
      const sdk = new FakeSdk(() => once(result()));
      const h = harness(sdk);
      h.stdin.push(line);
      expect(await run(h.deps)).toBe(EXIT.invalid);
      expect(types(h.out)).toEqual(["tandem_error", "tandem_exit"]);
      expect(h.out[0]).toMatchObject({ code: "invalid_request" });
      expect(h.out[1]).toMatchObject({ code: 4, reason: "invalid_request" });
      expect(sdk.options).toBeNull();
    }
  });

  test("no request at all is exit 4", async () => {
    const h = harness(new FakeSdk(() => once(result())));
    h.stdin.end();
    expect(await run(h.deps)).toBe(EXIT.invalid);
  });

  test("a missing Claude Code is exit 4, naming the path", async () => {
    const sdk = new FakeSdk(() => once(result()));
    const h = harness(sdk);
    h.stdin.push(request({ claude_path: "/nowhere/claude" }));
    expect(await run(h.deps)).toBe(EXIT.invalid);
    expect(h.out[0]).toMatchObject({ code: "claude_not_found" });
    expect(String(h.out[0]?.message)).toContain("/nowhere/claude");
    expect(sdk.options).toBeNull();
  });
});

describe("options passed to the SDK", () => {
  async function optionsFor(overrides: Record<string, unknown> = {}, platform: NodeJS.Platform = "darwin") {
    const sdk = new FakeSdk(() => once(result()));
    const h = harness(sdk, { platform });
    h.stdin.push(request(overrides));
    await run(h.deps);
    if (!sdk.options) throw new Error("the SDK was not started");
    return sdk.options;
  }

  test("the request's settings, the Foundry contract and the decision tool are set", async () => {
    const schema = { type: "object" };
    const options = await optionsFor({ output_schema: schema, resume: "sess-9", permission_mode: "plan" });
    expect(options.cwd).toBe("/work/tree");
    expect(options.model).toBe("claude-sonnet-5-5");
    expect(options.maxTurns).toBe(40);
    expect(options.pathToClaudeCodeExecutable).toBe(CLAUDE);
    expect(options.settingSources).toEqual(["project"]);
    expect(options.permissionMode).toBe("plan");
    expect(options.resume).toBe("sess-9");
    expect(options.outputFormat).toEqual({ type: "json_schema", schema });
    expect(options.allowedTools).toEqual(["Read", "Grep", DECISION_TOOL]);
    expect(options.disallowedTools).toEqual(["WebFetch", ...BASELINE_DENIED_TOOLS]);
    expect(options.systemPrompt).toMatchObject({ type: "preset", preset: "claude_code" });
    const append = (options.systemPrompt as { append: string }).append;
    expect(append).toContain("coder");
    expect(append).toContain("foundry_decision");
    expect(Object.keys(options.mcpServers ?? {})).toEqual(["foundry"]);
    expect(typeof options.canUseTool).toBe("function");
    expect(typeof options.stderr).toBe("function");
  });

  test("the agent never pushes or talks to a forge itself", () => {
    expect(BASELINE_DENIED_TOOLS).toEqual(["Bash(git push *)", "Bash(gh *)", "Bash(glab *)"]);
  });

  test("no resume and no schema are left unset", async () => {
    const options = await optionsFor();
    expect("resume" in options).toBe(false);
    expect("outputFormat" in options).toBe(false);
    expect(options.permissionMode).toBe("default");
  });

  test("the environment is filtered before it reaches Claude Code", async () => {
    const options = await optionsFor();
    expect(options.env).toEqual({ PATH: "/usr/bin", HOME: "/home/me", ANTHROPIC_API_KEY: "sk-ant-api03-test" });
  });

  test("Bash runs sandboxed on macOS and Linux, writing only to the write roots, and never unsandboxed", async () => {
    for (const platform of ["darwin", "linux"] as const) {
      const options = await optionsFor({}, platform);
      expect(options.sandbox).toEqual({
        enabled: true,
        failIfUnavailable: true,
        allowUnsandboxedCommands: false,
        autoAllowBashIfSandboxed: false,
        filesystem: { allowWrite: ["/work/tree"] },
      });
    }
    expect("sandbox" in (await optionsFor({}, "win32"))).toBe(false);
  });

  test("the Foundry socket is reachable from sandboxed Bash when the request names it", async () => {
    const options = await optionsFor({ unix_sockets: ["/repo/.factory/foundry.sock"] });
    expect(options.sandbox?.network).toEqual({ allowUnixSockets: ["/repo/.factory/foundry.sock"] });
  });

  test("a PreToolUse hook refuses file writes outside the write roots, and blocks if it fails", async () => {
    const options = await optionsFor();
    const matchers = options.hooks?.PreToolUse as HookCallbackMatcher[];
    expect(matchers).toHaveLength(2);
    expect(matchers.every((m) => m.onFailure === "block")).toBe(true);
    expect(matchers[1]?.matcher).toBeUndefined();
    const hook = matchers[0]?.hooks[0];
    if (!hook) throw new Error("no hook");
    const input = (tool: string, file: string): PreToolUseHookInput =>
      ({
        hook_event_name: "PreToolUse",
        tool_name: tool,
        tool_input: { file_path: file },
        tool_use_id: "tu-1",
        session_id: "s",
        transcript_path: "/t",
        cwd: "/work/tree",
      }) as PreToolUseHookInput;
    const signal = new AbortController().signal;
    expect(await hook(input("Write", "/etc/passwd"), "tu-1", { signal })).toMatchObject({
      hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny" },
    });
    expect(await hook(input("Write", "/work/tree/src/a.rs"), "tu-1", { signal })).toEqual({});
  });

  test("SDK stderr goes to the sidecar's stderr", async () => {
    const sdk = new FakeSdk(async function* (ctx) {
      ctx.options.stderr?.("claude: warming up\n");
      yield result();
    });
    const h = harness(sdk);
    h.stdin.push(request());
    await run(h.deps);
    expect(h.stderr).toEqual(["claude: warming up\n"]);
  });
});

describe("control from the host", () => {
  test("a permission request round-trips through the host", async () => {
    let answer: unknown;
    const sdk = new FakeSdk(async function* (ctx) {
      answer = await ctx.options.canUseTool?.("Bash", { command: "cargo test" }, {
        signal: new AbortController().signal,
        toolUseID: "tu-1",
        requestId: "r-1",
      });
      yield result();
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "tandem_permission_request"));
    const asked = h.out.find((line) => line.type === "tandem_permission_request");
    expect(asked).toMatchObject({ request_id: "perm-1", tool: "Bash", input: { command: "cargo test" } });
    h.stdin.push(JSON.stringify({ type: "permission_reply", request_id: "perm-1", behavior: "allow" }));
    expect(await done).toBe(EXIT.completed);
    expect(answer).toEqual({ behavior: "allow", updatedInput: { command: "cargo test" } });
  });

  test("a reply to an unknown request and a malformed line are reported, and the run goes on", async () => {
    const sdk = new FakeSdk(async function* (ctx) {
      await ctx.closed;
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    h.stdin.push(JSON.stringify({ type: "permission_reply", request_id: "perm-77", behavior: "allow" }));
    h.stdin.push("not json");
    await until(() => h.out.filter((line) => line.type === "tandem_error").length === 2);
    expect(h.out.filter((line) => line.type === "tandem_error").map((line) => line.code)).toEqual([
      "unknown_request",
      "invalid_control",
    ]);
    h.stdin.push(JSON.stringify({ type: "close" }));
    expect(await done).toBe(EXIT.stopped);
  });

  test("interrupt calls Query.interrupt, and an interrupted run is stopped", async () => {
    const sdk = new FakeSdk(async function* (ctx) {
      yield assistant("long job");
      while (!ctx.interrupted()) await Bun.sleep(5);
      yield result({ subtype: "error_during_execution", is_error: true });
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "assistant"));
    h.stdin.push(JSON.stringify({ type: "interrupt" }));
    expect(await done).toBe(EXIT.stopped);
    expect(sdk.interrupts).toBe(1);
    expect(h.out.at(-1)).toMatchObject({ code: 3, reason: "stopped" });
  });

  test("close calls Query.close and is exit 3", async () => {
    const sdk = new FakeSdk(async function* (ctx) {
      yield assistant("working");
      await ctx.closed;
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "assistant"));
    h.stdin.push(JSON.stringify({ type: "close" }));
    expect(await done).toBe(EXIT.stopped);
    expect(sdk.closes).toBe(1);
  });

  test("the host going away closes the run", async () => {
    const sdk = new FakeSdk(async function* (ctx) {
      await ctx.closed;
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    h.stdin.end();
    expect(await done).toBe(EXIT.stopped);
    expect(sdk.closes).toBe(1);
  });

  test("a stop signal closes the run", async () => {
    let stop: () => void = () => {};
    const sdk = new FakeSdk(async function* (ctx) {
      await ctx.closed;
    });
    const h = harness(sdk, { onStop: (handler) => (stop = handler) });
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "tandem_ready"));
    stop();
    expect(await done).toBe(EXIT.stopped);
  });

  test("a user message is streamed to the session", async () => {
    const texts: unknown[] = [];
    const sdk = new FakeSdk(async function* (ctx) {
      texts.push((await ctx.prompts.next()).value);
      yield assistant("first turn done");
      texts.push((await ctx.prompts.next()).value);
      yield result();
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "assistant"));
    h.stdin.push(JSON.stringify({ type: "user_message", text: "also update the docs" }));
    expect(await done).toBe(EXIT.completed);
    expect(texts[1]).toMatchObject({ message: { role: "user", content: "also update the docs" } });
  });

  test("open permission requests are denied when the run stops", async () => {
    let answer: unknown;
    const sdk = new FakeSdk(async function* (ctx) {
      const pending = ctx.options.canUseTool?.("Bash", { command: "x" }, {
        signal: new AbortController().signal,
        toolUseID: "tu-1",
        requestId: "r-1",
      });
      void pending?.then((value) => (answer = value));
      await ctx.closed;
    });
    const h = harness(sdk);
    h.stdin.push(request());
    const done = run(h.deps);
    await until(() => h.out.some((line) => line.type === "tandem_permission_request"));
    h.stdin.push(JSON.stringify({ type: "close" }));
    await done;
    await until(() => answer !== undefined);
    expect(answer).toMatchObject({ behavior: "deny" });
  });
});
