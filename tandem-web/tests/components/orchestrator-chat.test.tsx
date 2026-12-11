import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, within, waitFor } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { OrchestratorChat } from "../../src/components/factory/orchestrator-chat";
import type { SdkAgentInfo, TranscriptPage } from "../../src/domain/models/factory";

useDom();
const body = () => within(document.body);

const IDEA = "i-7k2m9q4d";
const REQUEST = "11111111-2222-4333-8444-555555555555";
const realFetch = globalThis.fetch;
let posts: Array<{ url: string; body: unknown }> = [];
let page: TranscriptPage;
let postStatus = 200;

function info(overrides: Partial<SdkAgentInfo> = {}): SdkAgentInfo {
  return { state: "idle", stale: false, auth_mode: "subscription", cost_usd: 0.1, ...overrides };
}

beforeEach(() => {
  posts = [];
  postStatus = 200;
  page = {
    idea_id: IDEA,
    entries: [
      { seq: 1, ts: 1, kind: "user", detail: "plan it" },
      { seq: 2, ts: 2, kind: "assistant", detail: "Here is the plan." },
    ],
    last_seq: 2,
    agent: info(),
  };
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (init?.method === "POST") {
      posts.push({ url: String(input), body: JSON.parse(String(init.body)) });
      const body = postStatus === 200 ? { ok: true } : { error: { message: "Too many agent commands." } };
      return new Response(JSON.stringify(body), { status: postStatus });
    }
    return new Response(JSON.stringify(page), { status: 200 });
  }) as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = realFetch;
  cleanup();
});

function setField(el: HTMLElement, value: string) {
  const input = el as HTMLTextAreaElement;
  fireEvent.focus(input);
  fireEvent.change(input, { target: { value } });
  Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")?.set?.call(input, value);
  fireEvent.input(input);
  fireEvent.keyUp(input);
}

const mount = () => render(<OrchestratorChat workspaceId="ws-1" ideaId={IDEA} pollMs={0} />);

describe("OrchestratorChat", () => {
  it("shows the transcript as a polite live log", async () => {
    mount();
    const log = await body().findByRole("log");
    expect(log.getAttribute("aria-live")).toBe("polite");
    expect(log.textContent).toContain("Here is the plan.");
  });

  it("shows markup from the transcript as text", async () => {
    page.entries = [{ seq: 1, ts: 1, kind: "assistant", detail: '<img src=x onerror="alert(1)">' }];
    mount();
    const log = await body().findByRole("log");
    expect(log.textContent).toContain("<img src=x");
    expect(log.querySelector("img")).toBeNull();
  });

  it("renders nothing for an idea without a chat session", async () => {
    page = { idea_id: IDEA, entries: [], last_seq: 0, agent: null };
    const { container } = mount();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(container.textContent).toBe("");
  });

  it("disables send until there is text, then posts the message", async () => {
    mount();
    const send = (await body().findByRole("button", { name: "Send" })) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    setField(body().getByLabelText("Message to the Orchestrator"), "add tests");
    expect(send.disabled).toBe(false);
    fireEvent.click(send);
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0].url).toContain(`/factory/agents/orchestrator%3A${IDEA}/control`);
    expect(posts[0].body).toEqual({ action: "message", message: "add tests" });
  });

  it("focuses a permission request, allows once, and denies on Escape", async () => {
    page.agent = info({
      state: "awaiting input",
      pending_permission: { request_id: REQUEST, tool: "Bash", summary: "git push" },
    });
    mount();
    const dialog = await body().findByRole("alertdialog");
    expect(dialog.textContent).toContain("git push");
    const allow = body().getByRole("button", { name: "Allow once" });
    await waitFor(() => expect(document.activeElement).toBe(allow));
    fireEvent.click(allow);
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0].body).toEqual({ action: "permission", requestId: REQUEST, decision: "allow" });
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(posts).toHaveLength(2));
    expect(posts[1].body).toEqual({ action: "permission", requestId: REQUEST, decision: "deny" });
  });

  it("keeps the draft and says why when sending fails", async () => {
    postStatus = 429;
    mount();
    const input = (await body().findByLabelText("Message to the Orchestrator")) as HTMLTextAreaElement;
    setField(input, "hello");
    fireEvent.click(body().getByRole("button", { name: "Send" }));
    expect((await body().findByRole("alert")).textContent).toContain("Too many");
    expect(input.value).toBe("hello");
  });

  it("offers no input once the session has ended", async () => {
    page.agent = info({ state: "stopped" });
    mount();
    await body().findByRole("log");
    expect(body().queryByRole("button", { name: "Send" })).toBeNull();
    expect(body().getByRole("button", { name: "Relaunch" })).toBeTruthy();
  });

  it("stops and interrupts only after a second click", async () => {
    page.agent = info({ state: "running" });
    mount();
    for (const [first, second, action] of [
      ["Interrupt", "Confirm interrupt", "interrupt"],
      ["Stop", "Confirm stop", "stop"],
    ]) {
      const before = posts.length;
      fireEvent.click(await body().findByRole("button", { name: first }));
      expect(posts).toHaveLength(before);
      fireEvent.click(body().getByRole("button", { name: second }));
      await waitFor(() => expect(posts).toHaveLength(before + 1));
      expect(posts[before].body).toEqual({ action });
    }
  });

  it("says it is disconnected and retries on request", async () => {
    const working = globalThis.fetch;
    globalThis.fetch = (async () => new Response("{}", { status: 500 })) as unknown as typeof fetch;
    mount();
    const retry = await body().findByRole("button", { name: "Retry" });
    globalThis.fetch = working;
    fireEvent.click(retry);
    await body().findByText("Here is the plan.");
    expect(body().queryByRole("button", { name: "Retry" })).toBeNull();
  });

  it("does not take focus from a message being typed", async () => {
    mount();
    const input = (await body().findByLabelText("Message to the Orchestrator")) as HTMLTextAreaElement;
    setField(input, "wait, first");
    input.focus();
    page.agent = info({
      state: "awaiting input",
      pending_permission: { request_id: REQUEST, tool: "Bash", summary: "git push" },
    });
    postStatus = 429;
    fireEvent.click(body().getByRole("button", { name: "Send" }));
    await body().findByRole("alert");
    input.focus();
    postStatus = 200;
    page.entries = [{ seq: 3, ts: 3, kind: "tool", detail: "Bash" }];
    fireEvent.click(body().getByRole("button", { name: "Refresh" }));
    await body().findByRole("alertdialog");
    expect(document.activeElement).toBe(input);
  });
});

