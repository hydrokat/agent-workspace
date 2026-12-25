import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import pkg from "../package.json" with { type: "json" };
import { MAX_LINE_BYTES } from "../src/protocol.ts";
import { request } from "./helpers.ts";

const MAIN = join(import.meta.dir, "../src/main.ts");

async function sidecar(stdin: string): Promise<{ code: number; lines: Record<string, unknown>[] }> {
  const child = Bun.spawn([process.execPath, MAIN], { stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  child.stdin.write(stdin);
  await child.stdin.end();
  const out = await new Response(child.stdout).text();
  const code = await child.exited;
  const lines = out
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => JSON.parse(line) as Record<string, unknown>);
  return { code, lines };
}

describe("the sidecar process", () => {
  test("a refused request exits 4 after an error line and an exit line", async () => {
    const { code, lines } = await sidecar(`${request({ permission_mode: "bypassPermissions" })}\n`);
    expect(code).toBe(4);
    expect(lines.map((line) => line.type)).toEqual(["tandem_error", "tandem_exit"]);
    expect(lines[1]).toMatchObject({ code: 4, reason: "invalid_request" });
  });

  test("a Claude Code path that does not exist exits 4", async () => {
    const { code, lines } = await sidecar(`${request({ claude_path: "/nonexistent/claude" })}\n`);
    expect(code).toBe(4);
    expect(lines[0]).toMatchObject({ type: "tandem_error", code: "claude_not_found" });
  });

  test("an endless first line is cut at 1 MiB and refused", async () => {
    const { code, lines } = await sidecar("x".repeat(MAX_LINE_BYTES * 2));
    expect(code).toBe(4);
    expect(String(lines[0]?.message)).toContain("larger than 1 MiB");
  });

  test("no input at all exits 4", async () => {
    const { code } = await sidecar("");
    expect(code).toBe(4);
  });
});

describe("the self-check", () => {
  test("answers with the pinned SDK and needs no run request", async () => {
    const child = Bun.spawn([process.execPath, MAIN, "--self-check"], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
    const out = await new Response(child.stdout).text();
    expect(await child.exited).toBe(0);
    const line = JSON.parse(out.trim()) as Record<string, unknown>;
    expect(line.type).toBe("tandem_self_check");
    expect(line.sdk_version).toBe(pkg.dependencies["@anthropic-ai/claude-agent-sdk"]);
  });
});
