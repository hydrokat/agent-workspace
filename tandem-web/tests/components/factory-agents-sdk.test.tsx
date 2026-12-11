import { afterEach, describe, expect, it } from "bun:test";
import { cleanup, fireEvent, render, within } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { AgentsView } from "../../src/components/factory/agents-view";
import type { AgentControlRequest, GlobalAgentSummary } from "../../src/domain/models/factory";

useDom();
const body = () => within(document.body);
afterEach(cleanup);

const IDEA = "i-7k2m9q4d";

const chat: GlobalAgentSummary = {
  idea_id: IDEA,
  idea_title: "Bulk export",
  job_id: `orchestrator:${IDEA}`,
  run_id: "",
  stage: "orchestrator",
  attempt: 1,
  cli: "claude",
  model: "claude-opus-4-6",
  role: "orchestrator",
  source: "user",
  job_state: "running",
  pane_id: "%4",
  pane_alive: true,
  has_result: false,
  runtime: "sdk",
  sdk: { state: "awaiting input", stale: false, auth_mode: "subscription", cost_usd: 0.25 },
};

function renderView(agent: GlobalAgentSummary) {
  const sent: Array<[string, AgentControlRequest]> = [];
  const noop = async () => {};
  render(
    <AgentsView
      agents={[agent]}
      loading={false}
      busy={false}
      error={null}
      actionError={null}
      onRetry={() => {}}
      onOpenRun={() => {}}
      onSendMessage={noop}
      onTerminate={noop}
      onRelaunch={noop}
      onControl={async (agentId, request) => {
        sent.push([agentId, request]);
      }}
    />
  );
  return sent;
}

describe("SDK agents in the Agents view", () => {
  it("shows the session state and cost", () => {
    renderView(chat);
    expect(body().getAllByText("awaiting input").length).toBeGreaterThan(0);
    expect(body().getAllByText("$0.25").length).toBeGreaterThan(0);
  });

  it("interrupts only after a confirmation", () => {
    const sent = renderView(chat);
    fireEvent.click(body().getAllByRole("button", { name: "Interrupt" })[0]);
    expect(sent).toHaveLength(0);
    fireEvent.click(body().getByRole("button", { name: "Confirm interrupt" }));
    expect(sent).toEqual([[chat.job_id, { action: "interrupt" }]]);
  });

  it("offers only relaunch once the chat has ended", () => {
    const sent = renderView({
      ...chat,
      job_state: "running",
      sdk: { ...chat.sdk!, state: "stopped" },
    });
    expect(body().queryByRole("button", { name: "Interrupt" })).toBeNull();
    expect(body().queryByRole("button", { name: "Message" })).toBeNull();
    fireEvent.click(body().getAllByRole("button", { name: "Relaunch" })[0]);
    expect(sent[0]).toEqual([chat.job_id, { action: "relaunch" }]);
  });
});
