import type { SharedSummary } from "../../gen/SharedSummary.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { BodyHtml } from "../messages/body-html.tsx";

function newerLabel(count: number): string {
  return count === 1 ? "1 newer reply" : `${count} newer replies`;
}

function statusLabel(summary: SharedSummary): string {
  switch (summary.status) {
    case "pending":
      return "Summarizing…";
    case "ready":
      return summary.agent.name;
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
    case "expired":
      return "Expired";
    case "invalidated":
      return "Outdated";
  }
}

export function newSummaryKey(): string {
  return crypto.randomUUID();
}

export function ThreadSummaryPanel({
  threadId,
  summaries,
  busyKey,
  onBusyChange,
  onRefresh,
}: {
  readonly threadId: number;
  readonly summaries: readonly SharedSummary[];
  readonly busyKey: string | null;
  readonly onBusyChange: (key: string | null) => void;
  readonly onRefresh: () => void;
}) {
  if (summaries.length === 0) {
    return null;
  }

  const cancel = (summary: SharedSummary) => {
    onBusyChange(`cancel:${summary.requestId}`);
    void actions.summaries
      .cancel(summary.requestId)
      .then(onRefresh, (error: Error) =>
        toast({ title: "Couldn't cancel summary", description: error.message, tone: "danger" }),
      )
      .finally(() => onBusyChange(null));
  };

  const regenerate = (summary: SharedSummary) => {
    onBusyChange(`req:${summary.scopeKey}`);

    const body =
      summary.scope === "block"
        ? { scope: "block" as const, messageIds: summary.sourceIds, refresh: true }
        : { scope: "thread" as const, refresh: true };

    void actions.summaries
      .request(threadId, body, newSummaryKey())
      .then(onRefresh, (error: Error) =>
        toast({ title: "Couldn't summarize", description: error.message, tone: "danger" }),
      )
      .finally(() => onBusyChange(null));
  };

  return (
    <section className="thread-summaries" aria-label="Summaries">
      {summaries.map((summary) => (
        <div
          key={summary.scopeKey}
          className="thread-summary-card"
          data-scope={summary.scopeKey}
          data-status={summary.status}
        >
          <div className="thread-summary-head">
            <span className="thread-summary-title">
              <Icon name="file-text" size={12} />
              <span>{summary.scope === "block" ? "Agent replies" : "Summary"}</span>
              <span className="thread-summary-meta">
                {statusLabel(summary)}
                {summary.modelLabel === null ? "" : ` · ${summary.modelLabel}`}
              </span>
            </span>
            <div className="thread-summary-actions">
              {summary.stale ? (
                <span className="thread-summary-stale tabular">
                  {newerLabel(summary.newerCount)}
                </span>
              ) : null}
              {summary.canCancel ? (
                <Button
                  variant="ghost"
                  size="sm"
                  loading={busyKey === `cancel:${summary.requestId}`}
                  disabled={busyKey !== null}
                  onClick={() => cancel(summary)}
                >
                  Cancel
                </Button>
              ) : null}
              {summary.status !== "pending" ? (
                <Button
                  variant="ghost"
                  size="sm"
                  icon="refresh-cw"
                  loading={busyKey === `req:${summary.scopeKey}`}
                  disabled={busyKey !== null}
                  onClick={() => regenerate(summary)}
                >
                  Refresh
                </Button>
              ) : null}
            </div>
          </div>
          {summary.bodyHtml !== null && summary.bodyHtml !== "" ? (
            <div className="thread-summary-body">
              <BodyHtml html={summary.bodyHtml} className="thread-summary-markdown" />
            </div>
          ) : null}
          {summary.status === "failed" && summary.errorMessage !== null ? (
            <p className="thread-summary-error">{summary.errorMessage}</p>
          ) : null}
          {summary.status === "invalidated" && summary.bodyHtml === null ? (
            <p className="thread-summary-error">Sources changed.</p>
          ) : null}
        </div>
      ))}
    </section>
  );
}
