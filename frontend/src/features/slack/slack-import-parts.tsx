/**
 * Pieces both import modals share: the step bar, progress bars, a segmented choice, polling, and
 * the last step (the import's live progress, then its summary).
 */
import { Link } from "@tanstack/react-router";
import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import type { SlackRun } from "../../gen/SlackRun.ts";
import { slack } from "../../sync/admin.ts";
import { Button } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { toast } from "../../ui/toast-store.ts";
import { adminFailure } from "../admin/admin-parts.tsx";
import { useBusy } from "../settings/settings-parts.tsx";
import { plural, windowPhrase } from "./slack-import-choices.ts";
import "./slack.css";

/** How often a running scan is read again. */
export const SCAN_POLL_MS = 1200;

/** How often an active import is read again. */
export const RUN_POLL_MS = 1500;

/** Polls stop after this many failed reads in a row, and say so. */
const MAX_FAILURES = 5;

/**
 * Runs `tick` every `intervalMs` while `active`, waiting for each answer before the next. Answers
 * whether reads keep failing (polling then stops until `active` changes).
 */
export function usePolling(
  active: boolean,
  intervalMs: number,
  tick: () => Promise<void>,
): boolean {
  const [failing, setFailing] = useState(false);
  const tickRef = useRef(tick);

  useEffect(() => {
    tickRef.current = tick;
  });

  useEffect(() => {
    if (!active) return;

    let live = true;
    let failures = 0;
    let timer = 0;

    const poll = () => {
      tickRef.current().then(
        () => {
          if (!live) return;

          failures = 0;
          setFailing(false);
          timer = window.setTimeout(poll, intervalMs);
        },
        () => {
          if (!live) return;

          failures += 1;

          if (failures >= MAX_FAILURES) {
            setFailing(true);

            return;
          }

          timer = window.setTimeout(poll, intervalMs * 2 ** failures);
        },
      );
    };

    timer = window.setTimeout(poll, intervalMs);

    return () => {
      live = false;
      window.clearTimeout(timer);
    };
  }, [active, intervalMs]);

  return active && failing;
}

export interface StepLabel {
  readonly key: string;
  readonly label: string;
}

/** The four steps across the top: done ones ticked, the current one marked. */
export function StepBar({
  steps,
  current,
}: {
  readonly steps: readonly StepLabel[];
  readonly current: string;
}) {
  const at = Math.max(
    0,
    steps.findIndex((step) => step.key === current),
  );

  return (
    <ol className="slack-stepbar" aria-label="Import steps">
      {steps.map((step, index) => {
        const state = index < at ? "done" : index === at ? "current" : "upcoming";

        return (
          <li
            key={step.key}
            className="slack-stepbar-step"
            data-state={state}
            aria-current={state === "current" ? "step" : undefined}
          >
            <span className="slack-stepbar-mark" aria-hidden="true">
              {state === "done" ? <Icon name="check" size={12} /> : index + 1}
            </span>
            <span className="slack-stepbar-label">{step.label}</span>
          </li>
        );
      })}
    </ol>
  );
}

/** A labelled progress bar; `value` null shows an indeterminate one. */
export function ProgressBar({
  value,
  label,
}: {
  readonly value: number | null;
  readonly label: string;
}) {
  return (
    <div
      className="slack-progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={value === null ? undefined : Math.round(value * 100)}
      data-indeterminate={value === null || undefined}
    >
      <span
        className="slack-progress-fill"
        style={value === null ? undefined : { inlineSize: `${Math.round(value * 100)}%` }}
      />
    </div>
  );
}

/** A radio group drawn as a segmented control. */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
  size = "md",
}: {
  readonly label: string;
  readonly options: readonly { readonly value: T; readonly label: string }[];
  readonly value: T;
  readonly onChange: (value: T) => void;
  readonly size?: "sm" | "md";
}) {
  const name = useId();

  return (
    <div className="slack-segmented" role="radiogroup" aria-label={label} data-size={size}>
      {options.map((option) => (
        <label key={option.value} className="slack-segment">
          <input
            type="radio"
            name={name}
            value={option.value}
            checked={value === option.value}
            onChange={() => onChange(option.value)}
          />
          <span className="slack-segment-label">{option.label}</span>
        </label>
      ))}
    </div>
  );
}

/** A quiet pill: a channel's type, where it was imported, a match's state. */
export function Pill({
  children,
  tone = "neutral",
  icon,
}: {
  readonly children: ReactNode;
  readonly tone?: "neutral" | "accent" | "success" | "warning";
  readonly icon?:
    | "lock"
    | "hash"
    | "check"
    | "circle-check"
    | "git-merge"
    | "plus"
    | "user"
    | "users";
}) {
  return (
    <span className="slack-pill" data-tone={tone}>
      {icon === undefined ? null : <Icon name={icon} size={12} />}
      {children}
    </span>
  );
}

const NOTICE_ICON = {
  neutral: "inbox",
  danger: "circle-alert",
  success: "circle-check",
} as const;

/** A centred message for an empty or failed step, with its actions. */
export function StepNotice({
  title,
  children,
  actions,
  tone = "neutral",
}: {
  readonly title: string;
  readonly children?: ReactNode;
  readonly actions?: ReactNode;
  readonly tone?: "neutral" | "danger" | "success";
}) {
  return (
    <section className="slack-notice" data-tone={tone} aria-label={title}>
      <Icon name={NOTICE_ICON[tone]} size={20} className="slack-notice-icon" />
      <h3 className="slack-notice-title">{title}</h3>
      {children === undefined ? null : <div className="slack-notice-body">{children}</div>}
      {actions === undefined ? null : <div className="slack-notice-actions">{actions}</div>}
    </section>
  );
}

// ── The last step: the import itself ────────────────────────────────────────────────────────

const ACTIVE_STATUSES = new Set(["queued", "running", "undoing"]);

/** What the confirmation inside the modal asks. */
export interface ModalAsk {
  readonly title: string;
  readonly message: string;
  readonly label: string;
  readonly run: () => void;
}

/**
 * An import's live state: read now, then again every RUN_POLL_MS while active. Cancelling and
 * undoing answer the run afterwards, so the step updates at once.
 */
export function useImportRun(admin: boolean, runId: number | null, onChanged: () => void) {
  // The run is kept with its id, so a switch to another run never shows the last one.
  const [stored, setStored] = useState<{ readonly id: number; readonly run: SlackRun } | null>(
    null,
  );

  const [error, setError] = useState<string | null>(null);
  const { busy, track } = useBusy();
  const changedRef = useRef(onChanged);
  // Whether the last answer was active, so settling is heard once.
  const wasActive = useRef(false);

  useEffect(() => {
    changedRef.current = onChanged;
  });

  const show = useCallback((fresh: SlackRun) => {
    if (wasActive.current && !fresh.active) changedRef.current();

    wasActive.current = fresh.active;
    setStored({ id: fresh.id, run: fresh });
  }, []);

  const read = useCallback(async () => {
    if (runId === null) return;

    show(await slack.status(admin, runId));
    setError(null);
  }, [admin, runId, show]);

  useEffect(() => {
    wasActive.current = false;
    setError(null);
    read().catch((failure: Error) => setError(failure.message));
  }, [read]);

  const run = stored !== null && stored.id === runId ? stored.run : null;
  const active = runId !== null && (run === null || ACTIVE_STATUSES.has(run.status));
  const failing = usePolling(active && error === null, RUN_POLL_MS, read);

  const write = (key: "cancel" | "undo", title: string) => {
    if (runId === null) return;

    void track(
      key,
      (key === "cancel" ? slack.cancel(admin, runId) : slack.undo(admin, runId)).then(
        (change) => {
          show(change.run);
          toast({ title: change.notice, tone: "success" });
          changedRef.current();
        },
        (failure: Error) => adminFailure(title, failure),
      ),
    );
  };

  const retry = () => {
    setError(null);
    read().catch((failure: Error) => setError(failure.message));
  };

  return {
    run,
    error: error ?? (failing ? "Lost touch with the import." : null),
    busy,
    cancel: () => write("cancel", "Couldn't cancel the import"),
    undo: () => write("undo", "Couldn't undo the import"),
    retry,
  };
}

export type ImportRun = ReturnType<typeof useImportRun>;

/** "3 of 8 channels" style progress words for the run's conversations. */
function conversationProgress(run: SlackRun, noun: string): string {
  return `${run.completedConversations} of ${plural(run.totalConversations, noun)}`;
}

/** The import step's body: live progress while it runs, the summary once it settles. */
export function ImportRunBody({
  state,
  noun,
  onOpenRoom,
}: {
  readonly state: ImportRun;
  /** "channel" or "conversation". */
  readonly noun: string;
  /** Called as a room link is followed: the modal closes. */
  readonly onOpenRoom: () => void;
}) {
  const { run, error, retry } = state;

  if (run === null) {
    return error === null ? (
      <div className="slack-run-step" aria-busy="true">
        <ProgressBar value={null} label="Import progress" />
        <p className="text-muted">Starting the import…</p>
      </div>
    ) : (
      <StepNotice
        title="Couldn't load the import"
        tone="danger"
        actions={<Button onClick={retry}>Try again</Button>}
      >
        <p>{error}</p>
      </StepNotice>
    );
  }

  const counts = run.counts;
  const total = Math.max(run.totalConversations, 1);
  const running = ACTIVE_STATUSES.has(run.status);

  return (
    <div className="slack-run-step">
      <section className="slack-run-head" aria-label="Import status" aria-live="polite">
        <p className="slack-run-status" data-status={run.status}>
          <Icon
            name={
              run.status === "completed"
                ? "circle-check"
                : run.status === "failed"
                  ? "circle-alert"
                  : run.status === "undone" || run.status === "cancelled"
                    ? "undo-2"
                    : "loader-circle"
            }
            size={16}
          />
          {runHeadline(run)}
        </p>
        {running ? (
          <ProgressBar
            value={run.status === "queued" ? null : run.completedConversations / total}
            label="Import progress"
          />
        ) : null}
        <p className="slack-run-detail text-muted">
          {[
            run.totalConversations > 0 ? conversationProgress(run, noun) : null,
            run.windowPreset === null ? null : windowPhrase(run.windowPreset),
            "No files",
          ]
            .filter((part) => part !== null)
            .join(" · ")}
        </p>
        {running && run.current !== null ? (
          <p className="slack-run-detail">
            Now importing <strong>{run.current}</strong>
          </p>
        ) : null}
        {run.status === "queued" && run.queuedBehind ? (
          <p className="slack-run-detail text-muted">
            Waiting for another Slack import to finish first. It starts on its own.
          </p>
        ) : null}
        {run.error === null ? null : <p className="slack-error">{run.error}</p>}
        {error === null ? null : (
          <p className="slack-run-detail slack-error">
            {error}{" "}
            <Button size="sm" variant="ghost" onClick={retry}>
              Try again
            </Button>
          </p>
        )}
      </section>
      {counts === null ? null : (
        <dl className="slack-run-counts" aria-label="Imported so far">
          <div>
            <dt>Messages</dt>
            <dd>{counts.messages}</dd>
          </div>
          <div>
            <dt>Replies</dt>
            <dd>{counts.replies}</dd>
          </div>
          <div>
            <dt>Threads</dt>
            <dd>{counts.threads}</dd>
          </div>
          <div>
            <dt>Reactions</dt>
            <dd>{counts.reactions}</dd>
          </div>
        </dl>
      )}
      {run.status === "completed" && run.importedRooms.length > 0 ? (
        <section className="slack-run-rooms" aria-label="Imported rooms">
          <h3 className="slack-subheading">Open in Smartfire</h3>
          <ul className="slack-room-links">
            {run.importedRooms.map((room) => (
              <li key={`${room.conversationId}-${room.roomId}`}>
                <Link
                  to="/r/$roomId"
                  params={{ roomId: room.roomId }}
                  preload={false}
                  className="slack-room-link"
                  onClick={onOpenRoom}
                >
                  <Icon name={room.direct ? "user" : "hash"} size={14} />
                  <span className="slack-room-link-name">{room.roomName}</span>
                  <span className="text-faint">{room.action === "merge" ? "merged" : "new"}</span>
                </Link>
              </li>
            ))}
          </ul>
        </section>
      ) : null}
      {run.undoBlockedReason === null || run.status !== "completed" ? null : (
        <p className="settings-hint text-faint">{run.undoBlockedReason}</p>
      )}
    </div>
  );
}

function runHeadline(run: SlackRun): string {
  switch (run.status) {
    case "queued":
      return "Queued";
    case "running":
      return "Importing…";
    case "undoing":
      return "Undoing the import…";
    case "completed":
      return "Import complete";
    case "failed":
      return "The import stopped with an error";
    case "cancelled":
      return "Import cancelled";
    case "undone":
      return "Import undone";
  }
}

/**
 * The import step's footer: Cancel and Continue in background while it runs; Undo and
 * `moreLabel` once it finishes.
 */
export function ImportRunFooter({
  state,
  moreLabel,
  onMore,
  onClose,
  onAsk,
  extra,
}: {
  readonly state: ImportRun;
  readonly moreLabel: string;
  readonly onMore: () => void;
  readonly onClose: () => void;
  readonly onAsk: (ask: ModalAsk) => void;
  /** Anything else for the settled footer's start (a personal Disconnect). */
  readonly extra?: ReactNode;
}) {
  const { run, busy, cancel, undo } = state;

  if (run === null || ACTIVE_STATUSES.has(run.status)) {
    return (
      <>
        {run?.cancellable === true ? (
          <Button
            variant="ghost"
            loading={busy("cancel")}
            disabled={busy()}
            onClick={() =>
              onAsk({
                title: "Cancel import",
                message:
                  "Stop this import? It stops after the current conversation. What it already brought over stays until you undo it.",
                label: "Cancel import",
                run: cancel,
              })
            }
          >
            Cancel import
          </Button>
        ) : null}
        <Button variant="primary" data-autofocus onClick={onClose}>
          Continue in background
        </Button>
      </>
    );
  }

  return (
    <>
      {extra}
      <span className="slack-footer-spacer" />
      {run.undoable ? (
        <Button
          variant="danger"
          loading={busy("undo")}
          disabled={busy()}
          onClick={() =>
            onAsk({
              title: "Undo import",
              message:
                "Undo this import? The messages, reactions and rooms it brought over are removed. Rooms and messages that were already in Smartfire stay.",
              label: "Undo import",
              run: undo,
            })
          }
        >
          Undo import
        </Button>
      ) : null}
      <Button variant="secondary" onClick={onClose}>
        Done
      </Button>
      <Button variant="primary" data-autofocus onClick={onMore}>
        {moreLabel}
      </Button>
    </>
  );
}
