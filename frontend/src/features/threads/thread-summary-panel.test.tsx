import { render, screen } from "@testing-library/react";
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

describe("ThreadSummaryPanel", () => {
  it("renders sanitized summary, model label, stale reply count, and refresh button", () => {
    render(
      <ThreadSummaryPanel
        threadId={7}
        summaries={[fixture()]}
        busyKey={null}
        onBusyChange={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.getByText("Summary")).toBeTruthy();
    expect(screen.getByText("Helper · helium")).toBeTruthy();
    expect(screen.getByText("Shipped v1.")).toBeTruthy();
    expect(screen.getByText("2 newer replies")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh" })).toBeTruthy();
  });

  it("renders pending state with Cancel button for requester", () => {
    render(
      <ThreadSummaryPanel
        threadId={7}
        summaries={[
          fixture({
            status: "pending",
            canCancel: true,
            body: null,
            bodyHtml: null,
            modelLabel: null,
            stale: false,
            newerCount: 0,
          }),
        ]}
        busyKey={null}
        onBusyChange={vi.fn()}
        onRefresh={vi.fn()}
      />,
    );

    expect(screen.getByText("Summarizing…")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Cancel" })).toBeTruthy();
  });
});
