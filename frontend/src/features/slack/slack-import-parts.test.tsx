import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SlackRun } from "../../gen/SlackRun.ts";
import type { SlackRunChange } from "../../gen/SlackRunChange.ts";
import { RUN_POLL_MS, type RunApi, useImportRun, usePolling } from "./slack-import-parts.tsx";

const status = vi.fn<RunApi["status"]>();

const cancel = vi.fn<RunApi["cancel"]>();

const undo = vi.fn<RunApi["undo"]>();

/** The Slack endpoints the import step calls, answered by the test. */
const api: RunApi = { status, cancel, undo };

const RUNNING: SlackRun = {
  id: 12,
  kind: "workspace",
  mode: "import",
  status: "running",
  title: "Import #12",
  startedBy: "Grace",
  createdAt: "2026-11-30T12:00:00.000Z",
  startedAt: "2026-11-30T12:00:05.000Z",
  finishedAt: null,
  phase: "conversations",
  current: "#general",
  queuedBehind: false,
  windowPreset: null,
  totalConversations: 3,
  completedConversations: 1,
  importedRooms: [],
  people: null,
  counts: null,
  apiCalls: 41,
  issuesCount: 0,
  error: null,
  active: true,
  cancellable: true,
  undoable: false,
  undoBlockedReason: null,
  planReady: false,
  catchUp: false,
  conversations: [],
};

const CANCELLED: SlackRun = { ...RUNNING, status: "cancelled", active: false, cancellable: false };

const COMPLETED: SlackRun = {
  ...RUNNING,
  status: "completed",
  active: false,
  cancellable: false,
  completedConversations: 3,
};

/** The run an import modal shows: null once it closes. */
interface ShownRun {
  readonly runId: number | null;
}

/** A promise and the function that settles it, for answers that arrive when a test says. */
function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;

  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });

  return { promise, resolve };
}

/** Lets the timers run `ms` on and the answers they started settle. */
async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

beforeEach(() => {
  vi.useFakeTimers();
  status.mockReset();
  cancel.mockReset();
  undo.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("polling", () => {
  it("tells a tick that lands after polling stopped that it is no longer wanted", async () => {
    const answer = deferred<undefined>();
    const seen: boolean[] = [];

    const tick = vi.fn((live: () => boolean) =>
      answer.promise.then(() => {
        seen.push(live());
      }),
    );

    const { rerender } = renderHook(({ active }) => usePolling(active, 100, tick), {
      initialProps: { active: true },
    });

    await advance(100);
    expect(tick).toHaveBeenCalledTimes(1);

    rerender({ active: false });
    await act(async () => {
      answer.resolve(undefined);
      await answer.promise;
    });

    expect(seen).toEqual([false]);
  });

  it("gives up after failures in a row, and starts over on a new attempt", async () => {
    const tick = vi.fn(() => Promise.reject(new Error("offline")));

    const { result, rerender } = renderHook(({ attempt }) => usePolling(true, 100, tick, attempt), {
      initialProps: { attempt: 0 },
    });

    await advance(100 + 200 + 400 + 800 + 1600);
    expect(tick).toHaveBeenCalledTimes(5);
    expect(result.current).toBe(true);

    await advance(10_000);
    expect(tick).toHaveBeenCalledTimes(5);

    rerender({ attempt: 1 });
    expect(result.current).toBe(false);
    await advance(100);
    expect(tick).toHaveBeenCalledTimes(6);
  });
});

describe("an import's live state", () => {
  it("reads nothing while the modal is closed", async () => {
    renderHook(() => useImportRun(true, null, () => undefined, api));

    await advance(RUN_POLL_MS * 3);
    expect(status).not.toHaveBeenCalled();
  });

  it("stops reading once the modal closes", async () => {
    status.mockResolvedValue(RUNNING);

    const open: ShownRun = { runId: 12 };

    const { rerender } = renderHook(
      ({ runId }) => useImportRun(true, runId, () => undefined, api),
      { initialProps: open },
    );

    await advance(RUN_POLL_MS);
    const reads = status.mock.calls.length;

    expect(reads).toBeGreaterThan(0);

    rerender({ runId: null });
    await advance(RUN_POLL_MS * 4);
    expect(status).toHaveBeenCalledTimes(reads);
  });

  it("keeps a cancel's answer when a read started before it lands later", async () => {
    const slow = deferred<SlackRun>();

    status.mockResolvedValueOnce(RUNNING).mockReturnValueOnce(slow.promise);
    const cancelled: SlackRunChange = { run: CANCELLED, notice: "Import cancelled." };

    cancel.mockResolvedValue(cancelled);

    const { result } = renderHook(() => useImportRun(true, 12, () => undefined, api));

    await advance(0);
    expect(result.current.run?.status).toBe("running");

    // A poll goes out, then the cancel answers before it.
    await advance(RUN_POLL_MS);
    expect(status).toHaveBeenCalledTimes(2);
    await act(async () => {
      result.current.cancel();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.run?.status).toBe("cancelled");

    await act(async () => {
      slow.resolve(RUNNING);
      await slow.promise;
    });
    expect(result.current.run?.status).toBe("cancelled");
  });

  it("never moves back to running when a slow first read lands after a newer answer", async () => {
    const slow = deferred<SlackRun>();
    const seen: (string | undefined)[] = [];

    status.mockReturnValueOnce(slow.promise).mockResolvedValue(COMPLETED);

    const { result } = renderHook(() => {
      const state = useImportRun(true, 12, () => undefined, api);

      seen.push(state.run?.status);

      return state;
    });

    // Polling waits for the first read, so nothing overlaps it.
    await advance(RUN_POLL_MS * 3);
    expect(status).toHaveBeenCalledTimes(1);

    await act(async () => {
      slow.resolve(RUNNING);
      await slow.promise;
    });
    await advance(RUN_POLL_MS);
    expect(result.current.run?.status).toBe("completed");

    const finished = seen.indexOf("completed");

    expect(finished).toBeGreaterThan(-1);
    expect(seen.slice(finished)).not.toContain("running");
  });

  it("drops a slow read once a newer read for the same run has shown", async () => {
    const slow = deferred<SlackRun>();

    status.mockReturnValueOnce(slow.promise).mockResolvedValue(COMPLETED);

    const { result } = renderHook(() => useImportRun(true, 12, () => undefined, api));

    await act(async () => {
      result.current.retry();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.run?.status).toBe("completed");

    await act(async () => {
      slow.resolve(RUNNING);
      await slow.promise;
    });
    expect(result.current.run?.status).toBe("completed");
  });

  it("polls again after Try again, once reads had given up", async () => {
    status.mockResolvedValueOnce(RUNNING).mockRejectedValue(new Error("offline"));

    const { result } = renderHook(() => useImportRun(true, 12, () => undefined, api));

    // The first read settles, then polling starts.
    await advance(0);
    await advance(RUN_POLL_MS * 40);
    expect(result.current.error).toBe("Connection lost while checking import progress.");

    const gaveUp = status.mock.calls.length;

    await advance(RUN_POLL_MS * 40);
    expect(status).toHaveBeenCalledTimes(gaveUp);

    status.mockResolvedValue(RUNNING);
    await act(async () => {
      result.current.retry();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(result.current.error).toBeNull();

    await advance(RUN_POLL_MS);
    await advance(RUN_POLL_MS);
    // The one read Try again made, then polling every RUN_POLL_MS again.
    expect(status.mock.calls.length).toBeGreaterThanOrEqual(gaveUp + 3);
  });
});
