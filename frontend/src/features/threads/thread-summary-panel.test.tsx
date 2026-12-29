import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { SharedSummary } from "../../gen/SharedSummary.ts";
import { ThreadSummaryPanel } from "./thread-summary-panel.tsx";

function fixture(overrides: Partial<SharedSummary> = {}): SharedSummary {
  return {
    scope: "thread",
    scopeKey: "thread",
    status: "ready",
    requestId: 10,
    requesterId: 1,
    canCancel: false,
    agent: { id: 1, name: "Helper", avatarUrl: "" },
    body: "Shipped v1.",
    bodyHtml: '<div class="markdown-body"><p>Shipped v1.</p></div>',
    modelLabel: "helium",
    errorMessage: null,
    sourceIds: [100, 101],
    newerCount: 2,
    stale: true,
    updatedAt: "2026-12-29T19:00:00.000Z",
    completedAt: "2026-12-29T19:00:00.000Z",
    expiresAt: "2026-12-29T19:10:00.000Z",
    ...overrides,
  };
}

function panel(summary: SharedSummary, hasSummaryAgent = true) {
  const onRequest = vi.fn();
  const onCancel = vi.fn();

  render(
    <ThreadSummaryPanel
      summaries={[summary]}
      hasSummaryAgent={hasSummaryAgent}
      busyKey={null}
      onRequest={onRequest}
      onCancel={onCancel}
    />,
  );

  return { onRequest, onCancel };
}

describe("ThreadSummaryPanel", () => {
  it("shows the summary, its model and how many replies are newer, and refreshes it", async () => {
    const { onRequest } = panel(fixture());

    expect(screen.getByText("Summary")).toBeTruthy();
    expect(screen.getByText("Helper · helium")).toBeTruthy();
    expect(screen.getByText("Shipped v1.")).toBeTruthy();
    expect(screen.getByText("2 newer replies")).toBeTruthy();

    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(onRequest).toHaveBeenCalledExactlyOnceWith("thread", { scope: "thread", refresh: true });
  });

  it("refreshes a block over the same agent replies", async () => {
    const { onRequest } = panel(fixture({ scope: "block", scopeKey: "block:100" }));

    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(onRequest).toHaveBeenCalledExactlyOnceWith("block:100", {
      scope: "block",
      messageIds: [100, 101],
      refresh: true,
    });
  });

  it("lets its requester cancel a pending one", async () => {
    const { onCancel } = panel(
      fixture({
        status: "pending",
        canCancel: true,
        body: null,
        bodyHtml: null,
        modelLabel: null,
        stale: false,
        newerCount: 0,
      }),
    );

    expect(screen.getByText("Summarizing…")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onCancel).toHaveBeenCalledExactlyOnceWith(10);
  });

  it("offers no refresh to someone without a summary agent", () => {
    panel(fixture(), false);

    expect(screen.getByText("Shipped v1.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Refresh" })).toBeNull();
  });
});
