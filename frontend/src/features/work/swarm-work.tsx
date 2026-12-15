import { useEffect, useState } from "react";
import type { AgentApproval } from "../../gen/AgentApproval";
import type { SwarmReport } from "../../gen/SwarmReport.ts";
import type { SwarmStakes } from "../../gen/SwarmStakes.ts";
import type { SwarmWork } from "../../gen/SwarmWork.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Accordion } from "../../ui/accordion.tsx";
import { Button } from "../../ui/button.tsx";
import { toast } from "../../ui/toast-store.ts";
import {
  BudgetEditor,
  BudgetFields,
  BudgetMeters,
  parseBudget,
  SwarmRelationships,
  useBudgetDraft,
} from "./swarm-controls.tsx";
import "./work.css";

const REPORT_LABELS = {
  done: "Done",
  partial: "Partial",
  infeasible: "Infeasible",
  failed: "Failed",
  blocked: "Blocked",
} satisfies Record<SwarmReport["kind"], string>;

const stakesOptions: readonly SwarmStakes[] = ["low", "normal", "high"];

function Report({ report }: { readonly report: SwarmReport }) {
  return (
    <Accordion title={`${REPORT_LABELS[report.kind]} · Attempt ${report.attempt}`}>
      <p className="work-swarm-report">{report.body ?? "Report content was redacted."}</p>
      {report.evidence === null ? null : (
        <dl className="work-swarm-report">
          <dt>Obstacle</dt>
          <dd>{report.evidence.obstacle}</dd>
          <dt>Attempts</dt>
          <dd>{report.evidence.attempted}</dd>
          <dt>Alternatives</dt>
          <dd>{report.evidence.alternatives}</dd>
        </dl>
      )}
    </Accordion>
  );
}

export function useSwarmWork(threadId: number) {
  const roomId = useStore((state) => {
    const thread = state.threads[threadId];

    if (thread?.visibility !== "public" || thread.parentMessageId !== null) return null;

    const room =
      state.rooms[thread.roomId]?.detail?.room ?? state.sidebar.rows[thread.roomId]?.room;

    return room?.kind === "board" ? thread.roomId : null;
  });

  const [snapshot, setSnapshot] = useState<{
    readonly threadId: number;
    readonly work: SwarmWork;
  } | null>(null);

  const [refresh, setRefresh] = useState(0);

  const signal = useStore((state) =>
    roomId === null ? 0 : (state.boardAutomationsChanged[roomId] ?? 0),
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: a manual refresh or a board change reloads the snapshot
  useEffect(() => {
    if (roomId === null) return;

    const lifetime = new AbortController();

    let tick: number | undefined;

    const load = () => {
      void actions.swarm.work(threadId, lifetime.signal).then(
        (work) => {
          if (lifetime.signal.aborted) return;

          setSnapshot({ threadId, work });

          if (work.enabled || work.task !== null) {
            tick ??= window.setInterval(() => {
              if (!document.hidden) load();
            }, 5_000);
          } else if (tick !== undefined) {
            window.clearInterval(tick);
            tick = undefined;
          }
        },
        () => undefined,
      );
    };

    load();

    return () => {
      lifetime.abort();
      window.clearInterval(tick);
    };
  }, [refresh, roomId, signal, threadId]);

  return {
    work: roomId !== null && snapshot?.threadId === threadId ? snapshot.work : null,
    reload: () => setRefresh((previous) => previous + 1),
  };
}

export function SwarmWorkPanel({
  roomId,
  threadId,
  work,
  reload,
}: {
  readonly roomId: number;
  readonly threadId: number;
  readonly work: SwarmWork;
  readonly reload: () => void;
}) {
  const [stakes, setStakes] = useState<SwarmStakes>("normal");
  const [pending, setPending] = useState(false);
  const [customBudget, setCustomBudget] = useState(false);
  const [draft, setDraft] = useBudgetDraft();
  const budget = customBudget ? parseBudget(draft) : null;
  const task = work.task;
  const canReopen = task !== null && (task.attempt > 1 || task.phase !== "open" || task.started);

  const change = async (operation: () => Promise<SwarmWork | AgentApproval>) => {
    setPending(true);

    try {
      await operation();
      reload();
    } catch (failure) {
      toast({
        title: "Couldn't update managed execution",
        description: failure instanceof Error ? failure.message : "Try again.",
        tone: "danger",
      });
    } finally {
      setPending(false);
    }
  };

  if (task === null && (!work.enabled || !work.canManage)) return null;

  return (
    <Accordion title="Managed execution">
      {task === null ? (
        <div className="work-swarm-actions">
          <label>
            Stakes{" "}
            <select
              value={stakes}
              onChange={(event) => {
                const picked = stakesOptions.find((option) => option === event.target.value);

                if (picked !== undefined) setStakes(picked);
              }}
            >
              <option value="low">Low</option>
              <option value="normal">Normal</option>
              <option value="high">High</option>
            </select>
          </label>
          <label>
            <input
              type="checkbox"
              checked={customBudget}
              onChange={(event) => setCustomBudget(event.target.checked)}
            />
            Set a budget
          </label>
          {customBudget ? <BudgetFields value={draft} onChange={setDraft} /> : null}
          <Button
            variant="secondary"
            size="sm"
            disabled={pending || (customBudget && budget === null)}
            onClick={() =>
              void change(() =>
                actions.swarm.create(threadId, budget === null ? { stakes } : { stakes, budget }),
              )
            }
          >
            Manage this post
          </Button>
        </div>
      ) : (
        <>
          <p>
            Attempt {task.attempt}
            {task.holdReason === null ? null : (
              <>
                {" "}
                · <span className="board-meta-item">Blocked</span>
              </>
            )}
          </p>
          {!work.enabled ? <p>Managed execution is off for this board.</p> : null}
          {task.bureaucracy.held ? (
            <div className="work-swarm-fields" role="status">
              <strong>Bureaucracy hold</strong>
              <span>This task reached its talk limit. The worker can still submit a report.</span>
              {work.canManage && work.enabled ? (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={pending}
                  onClick={() => void change(() => actions.swarm.clearHold(threadId))}
                >
                  Clear hold
                </Button>
              ) : null}
            </div>
          ) : null}
          <SwarmRelationships
            roomId={roomId}
            task={task}
            canEdit={work.enabled && work.canManage && task.phase !== "closed"}
            reload={reload}
          />
          {task.budget === null ? null : <BudgetMeters budget={task.budget} />}
          {work.enabled && work.canManage && task.phase === "open" ? (
            <BudgetEditor
              key={task.attempt}
              budget={task.budget}
              pending={pending}
              save={(budget) => void change(() => actions.swarm.updateBudget(threadId, budget))}
            />
          ) : null}
          {work.reports.map((report) => (
            <Report key={report.id} report={report} />
          ))}
          {work.canManage ? (
            <div className="work-swarm-actions">
              {task.approvalId !== null ? (
                <Button
                  variant="primary"
                  size="sm"
                  disabled={pending}
                  onClick={() => {
                    const approvalId = task.approvalId;

                    if (approvalId !== null) {
                      void change(() => actions.approvals.decide(approvalId, "approved", null));
                    }
                  }}
                >
                  Approve report
                </Button>
              ) : null}
              {canReopen ? (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={pending}
                  onClick={() => {
                    const approvalId = task.approvalId;
                    void change(() =>
                      approvalId === null
                        ? actions.swarm.reopen(threadId, task.attempt)
                        : actions.approvals.decide(approvalId, "denied", null),
                    );
                  }}
                >
                  Reopen task
                </Button>
              ) : null}
            </div>
          ) : null}
        </>
      )}
    </Accordion>
  );
}
