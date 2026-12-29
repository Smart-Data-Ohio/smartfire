import { useCallback, useEffect, useRef, useState } from "react";
import type { RequestSummary } from "../../gen/RequestSummary.ts";
import type { SharedSummary } from "../../gen/SharedSummary.ts";
import type { SpinOffItem } from "../../gen/SpinOffItem.ts";
import { actions } from "../../sync/runtime.ts";
import { toast } from "../../ui/toast-store.ts";

/** Lets the server's clock pass the expiry. */
const EXPIRY_GRACE_MS = 1000;

/** Spaces the reads when this clock runs ahead. */
const MIN_EXPIRY_WAIT_MS = 5000;

/**
 * What `read` says of the thread, and a function that reads it again. The pane keeps its state
 * between threads, so nothing read for another thread shows, and no slow answer replaces a later
 * one.
 */
function useThreadRead<T>(
  threadId: number,
  read: (threadId: number) => Promise<T>,
): readonly [value: T | null, reload: () => void] {
  const [held, setHeld] = useState<{ readonly threadId: number; readonly value: T } | null>(null);
  const shownThread = useRef(threadId);
  const latest = useRef(0);

  shownThread.current = threadId;

  const reload = useCallback(() => {
    if (shownThread.current !== threadId) {
      return;
    }

    latest.current += 1;

    const request = latest.current;

    void read(threadId).then(
      (value) => {
        if (request === latest.current) setHeld({ threadId, value });
      },
      () => undefined,
    );
  }, [threadId, read]);

  return [held?.threadId === threadId ? held.value : null, reload];
}

const NO_SUMMARIES: readonly SharedSummary[] = [];

const NO_SPIN_OFFS: readonly SpinOffItem[] = [];

function nextExpiry(summaries: readonly SharedSummary[]): number | null {
  const pending = summaries.filter((summary) => summary.status === "pending");

  return pending.length === 0
    ? null
    : Math.min(...pending.map((summary) => Date.parse(summary.expiresAt)));
}

export interface ThreadSummaries {
  readonly summaries: readonly SharedSummary[];
  readonly hasAgent: boolean;
  /** The request (`req:<scope key>`) or cancellation (`cancel:<id>`) on its way. */
  readonly busyKey: string | null;
  readonly request: (scopeKey: string, body: RequestSummary) => void;
  readonly cancel: (requestId: number) => void;
}

/** A thread's shared summaries, read again on each change and once a pending one expires. */
export function useThreadSummaries(threadId: number, ready: boolean): ThreadSummaries {
  const [list, reload] = useThreadRead(threadId, actions.summaries.list);

  const [busy, setBusy] = useState<{ readonly threadId: number; readonly key: string } | null>(
    null,
  );

  useEffect(() => {
    if (!ready) {
      return;
    }

    reload();

    return actions.summaries.watch(threadId, reload);
  }, [ready, threadId, reload]);

  useEffect(() => {
    const expiry = nextExpiry(list?.summaries ?? NO_SUMMARIES);

    if (expiry === null) {
      return;
    }

    const wait = Math.max(expiry - Date.now() + EXPIRY_GRACE_MS, MIN_EXPIRY_WAIT_MS);
    const timer = window.setTimeout(reload, wait);

    return () => window.clearTimeout(timer);
  }, [list, reload]);

  const run = (key: string, work: Promise<unknown>, failure: string) => {
    const started = { threadId, key };

    setBusy(started);

    void work
      .then(reload, (error: Error) =>
        toast({ title: failure, description: error.message, tone: "danger" }),
      )
      .finally(() => setBusy((held) => (held === started ? null : held)));
  };

  return {
    summaries: list?.summaries ?? NO_SUMMARIES,
    hasAgent: list?.hasEligibleAgent ?? false,
    busyKey: busy?.threadId === threadId ? busy.key : null,
    request: (scopeKey, body) =>
      run(
        `req:${scopeKey}`,
        actions.summaries.request(threadId, body, crypto.randomUUID()),
        "Couldn't summarize",
      ),
    cancel: (requestId) =>
      run(`cancel:${requestId}`, actions.summaries.cancel(requestId), "Couldn't cancel summary"),
  };
}

/** The spin-offs of a thread the viewer can read, read again on each change. */
export function useThreadSpinOffs(threadId: number, ready: boolean): readonly SpinOffItem[] {
  const [list, reload] = useThreadRead(threadId, actions.spinOffs.forThread);

  useEffect(() => {
    if (!ready) {
      return;
    }

    reload();

    return actions.spinOffs.watch(threadId, reload);
  }, [ready, threadId, reload]);

  return list?.spinOffs ?? NO_SPIN_OFFS;
}
