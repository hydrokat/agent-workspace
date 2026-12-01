import { afterEach, describe, expect, it } from "bun:test";
import React from "react";
import { cleanup, fireEvent, render, within } from "@testing-library/react";
import { useDom } from "../helpers/dom";
import { ResponsiveAppShell } from "../../src/components/layout/responsive-app-shell";
import { WorkspaceSwitcherSheet } from "../../src/components/workspaces/workspace-switcher-sheet";
import type { NavTabId } from "../../src/components/layout/mobile-bottom-nav";

useDom();
afterEach(cleanup);

function shell(activeTab: NavTabId, onSelectTab: (t: NavTabId) => void) {
  return render(
    <ResponsiveAppShell
      workspaces={[]}
      activeWorkspace={null}
      settings={null}
      connected
      activeTab={activeTab}
      onSelectTab={onSelectTab}
      onSelectWorkspace={() => {}}
    >
      <div>content</div>
    </ResponsiveAppShell>
  );
}

describe("Pull Requests navigation", () => {
  it("desktop sidebar has a Pull Requests item that selects the view", () => {
    const picked: NavTabId[] = [];
    const view = shell("status", (t) => picked.push(t));
    const nav = within(view.container).getByRole("button", { name: "Pull Requests" });
    expect(nav.getAttribute("aria-current")).toBeNull();
    fireEvent.click(nav);
    expect(picked).toEqual(["pull-requests"]);
  });

  it("marks the item current when the view is active", () => {
    const view = shell("pull-requests", () => {});
    const nav = within(view.container).getByRole("button", { name: "Pull Requests" });
    expect(nav.getAttribute("aria-current")).toBe("page");
  });

  it("keeps the existing mobile bottom nav items", () => {
    const view = shell("status", () => {});
    const bottom = within(view.container).getByRole("navigation", { name: "Mobile Navigation" });
    for (const label of ["Status", "Work", "Files", "Queries", "Terminal", "Settings"]) {
      expect(within(bottom).getByText(label)).toBeTruthy();
    }
  });

  it("mobile drawer offers Pull Requests and closes after selecting it", () => {
    let opened = 0;
    let open = true;
    render(
      <WorkspaceSwitcherSheet
        open
        onOpenChange={(o) => {
          open = o;
        }}
        workspaces={[]}
        activeWorkspaceId={null}
        onSelectWorkspace={() => {}}
        onOpenPullRequests={() => {
          opened += 1;
        }}
      />
    );
    fireEvent.click(within(document.body).getByRole("button", { name: "Pull Requests" }));
    expect(opened).toBe(1);
    expect(open).toBe(false);
  });

  it("drawer hides the entry when no handler is provided", () => {
    render(
      <WorkspaceSwitcherSheet
        open
        onOpenChange={() => {}}
        workspaces={[]}
        activeWorkspaceId={null}
        onSelectWorkspace={() => {}}
      />
    );
    expect(within(document.body).queryByRole("button", { name: "Pull Requests" })).toBeNull();
  });
});
