import { Link } from "@tanstack/react-router";
import type { SlackRunKind } from "../../gen/SlackRunKind.ts";
import type { SlackRunRow } from "../../gen/SlackRunRow.ts";
import type { SlackRunStatus } from "../../gen/SlackRunStatus.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { toast } from "../../ui/toast-store.ts";
import { auditTime } from "../admin/admin-format.ts";
import { adminFailure } from "../admin/admin-parts.tsx";
import { useBusy } from "../settings/settings-parts.tsx";
import { CONFIRM } from "./slack-format.ts";
import { type ModalAsk, Pill } from "./slack-import-parts.tsx";
import "./slack.css";

const STATUS: Record<
  SlackRunStatus,
  { readonly label: string; readonly tone: "neutral" | "accent" | "success" | "warning" }
> = {
  queued: { label: "Queued", tone: "accent" },
  running: { label: "Importing", tone: "accent" },
  undoing: { label: "Undoing", tone: "accent" },
  completed: { label: "Imported", tone: "success" },
  failed: { label: "Failed", tone: "warning" },
  cancelled: { label: "Cancelled", tone: "neutral" },
  undone: { label: "Undone", tone: "neutral" },
};

/** The imports a page lists: one kind's imports (old dry runs and previews stay on the full list). */
export function recentImports(
  runs: readonly SlackRunRow[],
  kind: SlackRunKind,
  limit: number,
): SlackRunRow[] {
  return runs.filter((run) => run.mode === "import" && run.kind === kind).slice(0, limit);
}

/**
 * A compact list of imports, newest first: each links to its run, with its status, and an Undo
 * for a completed one (asked first, through `onAsk`).
 */
export function RecentImports({
  admin,
  runs,
  label,
  onAsk,
  onChanged,
}: {
  readonly admin: boolean;
  readonly runs: readonly SlackRunRow[];
  readonly label: string;
  readonly onAsk: (ask: ModalAsk) => void;
  readonly onChanged: () => void;
}) {
  const { busy, track } = useBusy();

  const undo = (run: SlackRunRow) =>
    onAsk({
      title: "Undo import",
      message: CONFIRM.undo,
      label: "Undo import",
      run: () =>
        void track(
          `undo-${run.id}`,
          slack.undo(admin, run.id).then(
            (change) => {
              toast({ title: change.notice, tone: "success" });
              onChanged();
            },
            (error: Error) => adminFailure("Couldn't undo the import", error),
          ),
        ),
    });

  return (
    <ul className="slack-recent" aria-label={label}>
      {runs.map((run) => {
        const status = STATUS[run.status];

        return (
          <li key={run.id} className="slack-recent-row">
            {admin ? (
              <Link
                to="/admin/slack/runs/$runId"
                params={{ runId: `${run.id}` }}
                className="slack-recent-link"
              >
                Import #{run.id}
              </Link>
            ) : (
              <Link
                to="/settings/slack/$runId"
                params={{ runId: `${run.id}` }}
                className="slack-recent-link"
              >
                Import #{run.id}
              </Link>
            )}
            <span className="slack-recent-meta text-muted">
              {run.startedBy} · {auditTime(run.createdAt)}
            </span>
            <Pill tone={status.tone}>{status.label}</Pill>
            {run.status === "completed" ? (
              <Button
                size="sm"
                variant="ghost"
                icon="undo-2"
                loading={busy(`undo-${run.id}`)}
                disabled={busy()}
                onClick={() => undo(run)}
              >
                Undo
              </Button>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}
