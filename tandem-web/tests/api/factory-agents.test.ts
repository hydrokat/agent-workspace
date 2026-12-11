import { describe, expect, it } from "bun:test";
import { existsSync, readFileSync, statSync } from "node:fs";
import { CliTandemGateway } from "../../src/infrastructure/tandem/cli-tandem-gateway";
import { isListableGlobalAgent } from "../../src/domain/models/factory";

const IDEA = "i-7k2m9q4d";

describe("web agent control", () => {
  it("web_control_audited_with_web_actor", async () => {
    const calls: Array<{ args: string[]; timeout: unknown; file?: string; mode?: number; text?: string }> = [];
    const exec = (async (_bin: string, args: string[], options: { timeout?: number }) => {
      const at = args.indexOf("--file");
      const file = at >= 0 ? args[at + 1] : undefined;
      calls.push({
        args,
        timeout: options.timeout,
        file,
        mode: file ? statSync(file).mode & 0o777 : undefined,
        text: file ? readFileSync(file, "utf8") : undefined,
      });
      return { stdout: '{"ok":true}', stderr: "" };
    }) as never;
    const gateway = new CliTandemGateway("/bin/tandem", exec);

    await gateway.factoryAgentControl("/tmp", `orchestrator:${IDEA}`, {
      action: "message",
      message: "plan the secret feature",
    });
    await gateway.factoryAgentControl("/tmp", `orchestrator:${IDEA}`, {
      action: "permission",
      requestId: "11111111-2222-4333-8444-555555555555",
      decision: "deny",
    });

    expect(calls[0].args.join(" ")).not.toContain("secret feature");
    expect(calls[0].text).toBe("plan the secret feature");
    expect(calls[0].mode).toBe(0o600);
    expect(existsSync(calls[0].file!)).toBe(false);
    for (const call of calls) {
      expect(call.args.slice(call.args.indexOf("--actor"))).toEqual(["--actor", "web:user", "--json"]);
      expect(call.timeout).toBeGreaterThan(0);
    }
    expect(calls[1].args).toContain("--decision");
  });

  it("removes the message file when the command fails", async () => {
    let file = "";
    const exec = (async (_bin: string, args: string[]) => {
      file = args[args.indexOf("--file") + 1];
      throw Object.assign(new Error("boom"), { code: 1, stderr: "" });
    }) as never;
    const send = new CliTandemGateway("/bin/tandem", exec).factoryAgentControl(
      "/tmp",
      `orchestrator:${IDEA}`,
      { action: "message", message: "hello" }
    );
    await expect(send).rejects.toThrow();
    expect(file).not.toBe("");
    expect(existsSync(file)).toBe(false);
  });

  it("lists Orchestrator chats beside worker agents", () => {
    const row = { idea_id: IDEA, run_id: "", job_id: `orchestrator:${IDEA}` };
    expect(isListableGlobalAgent(row)).toBe(true);
    expect(isListableGlobalAgent({ ...row, job_id: "orchestrator:i-other000" })).toBe(false);
  });
});

describe("relaunching an Orchestrator", () => {
  it("resumes the idea's chat", async () => {
    const calls: string[][] = [];
    const exec = (async (_bin: string, args: string[]) => {
      calls.push(args);
      return { stdout: "{}", stderr: "" };
    }) as never;
    await new CliTandemGateway("/bin/tandem", exec).factoryAgentControl("/tmp", `orchestrator:${IDEA}`, {
      action: "relaunch",
    });
    expect(calls).toEqual([["factory", "idea", "resume", IDEA, "--json"]]);
  });
});
