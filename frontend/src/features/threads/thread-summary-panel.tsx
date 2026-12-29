import type { RequestSummary } from "../../gen/RequestSummary.ts";
import type { SharedSummary } from "../../gen/SharedSummary.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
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

/** Asks for the summary again, over the thread as it is now or the same agent replies. */
function refreshBody(summary: SharedSummary): RequestSummary {
  return summary.scope === "block"
    ? { scope: "block", messageIds: summary.sourceIds, refresh: true }
    : { scope: "thread", refresh: true };
}

export function ThreadSummaryPanel({
  summaries,
  hasSummaryAgent,
  busyKey,
  onRequest,
  onCancel,
}: {
  readonly summaries: readonly SharedSummary[];
  readonly hasSummaryAgent: boolean;
  readonly busyKey: string | null;
  readonly onRequest: (scopeKey: string, body: RequestSummary) => void;
  readonly onCancel: (requestId: number) => void;
}) {
  if (summaries.length === 0) {
    return null;
  }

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
                  onClick={() => onCancel(summary.requestId)}
                >
                  Cancel
                </Button>
              ) : null}
              {hasSummaryAgent && summary.status !== "pending" ? (
                <Button
                  variant="ghost"
                  size="sm"
                  icon="refresh-cw"
                  loading={busyKey === `req:${summary.scopeKey}`}
                  disabled={busyKey !== null}
                  onClick={() => onRequest(summary.scopeKey, refreshBody(summary))}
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
