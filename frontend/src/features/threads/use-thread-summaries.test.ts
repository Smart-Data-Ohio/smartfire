import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SharedSummary } from "../../gen/SharedSummary.ts";
import type { ThreadSummaryList } from "../../gen/ThreadSummaryList.ts";
import { actions } from "../../sync/runtime.ts";
import { useThreadSummaries } from "./use-thread-summaries.ts";

const NOW = Date.parse("2026-12-29T19:00:00.000Z");

function listOf(threadId: number, change: Partial<SharedSummary> = {}): ThreadSummaryList {
  return {
    roomId: 1,
    threadId,
    hasEligibleAgent: true,
    summaries: [
      {
        scope: "thread",
        scopeKey: "thread",
        status: "ready",
        requestId: threadId,
        requesterId: 1,
        canCancel: false,
        agent: { id: 1, name: "Helper", avatarUrl: "" },
        body: "Shipped.",
        bodyHtml: "<p>Shipped.</p>",
        modelLabel: null,
        errorMessage: null,
        sourceIds: [100],
        newerCount: 0,
        stale: false,
        updatedAt: "2026-12-29T19:00:00.000Z",
        completedAt: null,
        expiresAt: "2026-12-29T19:10:00.000Z",
        ...change,
      },
    ],
  };
}

const settle = () => act(async () => vi.advanceTimersByTimeAsync(0));

describe("useThreadSummaries", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW });
    vi.spyOn(actions.summaries, "watch").mockReturnValue(() => undefined);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("shows nothing from the last thread, however late its answer comes", async () => {
    const answers = new Map<number, (list: ThreadSummaryList) => void>();

    vi.spyOn(actions.summaries, "list").mockImplementation(
      (threadId) => new Promise((resolve) => answers.set(threadId, resolve)),
    );

    const { result, rerender } = renderHook(({ threadId }) => useThreadSummaries(threadId, true), {
      initialProps: { threadId: 7 },
    });

    answers.get(7)?.(listOf(7));
    await settle();
    expect(result.current.hasAgent).toBe(true);
    expect(result.current.summaries[0]?.requestId).toBe(7);

    rerender({ threadId: 8 });
    expect(result.current.summaries).toEqual([]);
    expect(result.current.hasAgent).toBe(false);

    answers.get(8)?.(listOf(8));
    await settle();
    answers.get(7)?.(listOf(7));
    await settle();
    expect(result.current.summaries[0]?.requestId).toBe(8);
  });

  it("reads again once a pending summary expires, and not after it closes", async () => {
    const list = vi
      .spyOn(actions.summaries, "list")
      .mockResolvedValue(listOf(7, { status: "pending" }));

    const { unmount } = renderHook(() => useThreadSummaries(7, true));

    await settle();
    expect(list).toHaveBeenCalledTimes(1);

    await act(async () => vi.advanceTimersByTimeAsync(600_000));
    expect(list).toHaveBeenCalledTimes(1);
    await act(async () => vi.advanceTimersByTimeAsync(1000));
    expect(list).toHaveBeenCalledTimes(2);

    unmount();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(list).toHaveBeenCalledTimes(2);
  });
});
