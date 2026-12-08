import { createContext, useContext, useEffect, useId, useState } from "react";
import type { SwarmBoard } from "../../gen/SwarmBoard.ts";
import type { SwarmTask } from "../../gen/SwarmTask.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import { toast } from "../../ui/toast-store.ts";

export const SwarmBoardTasks = createContext<ReadonlyMap<number, SwarmTask> | null>(null);

const PHASE_LABELS = {
  open: "Open",
  verifying: "Verifying",
  review: "In review",
  closed: "Closed",
  expired: "Expired",
} satisfies Record<SwarmTask["phase"], string>;

export function SwarmTaskBadge({ task }: { readonly task: SwarmTask }) {
  return (
    <span className="board-meta-item">
      {task.holdReason === null ? PHASE_LABELS[task.phase] : "Blocked"}
      {task.lease ? (
        <>
          {" · "}
          {task.lease.agentName} until{" "}
          <time dateTime={new Date(task.lease.untilMs).toISOString()}>
            {new Date(task.lease.untilMs).toLocaleTimeString([], {
              hour: "numeric",
              minute: "2-digit",
              second: "2-digit",
            })}
          </time>
        </>
      ) : null}
    </span>
  );
}

export function useBoardSwarmTask(taskId: number) {
  return useContext(SwarmBoardTasks)?.get(taskId);
}

export function BoardSwarmBadge({ taskId }: { readonly taskId: number }) {
  const task = useBoardSwarmTask(taskId);

  const projected = useStore((state) => state.threads[taskId]?.work?.unresolvedBlockerCount);
  const count = projected ?? task?.unresolvedBlockerCount ?? 0;

  return (
    <>
      {task === undefined ? null : <SwarmTaskBadge task={task} />}
      {count > 0 ? (
        <span className="board-status" data-status="blocked">
          Blocked by {count}
        </span>
      ) : null}
    </>
  );
}

export function useSwarmBoard(roomId: number, live = false) {
  const [snapshot, setSnapshot] = useState<{
    readonly roomId: number;
    readonly settings: SwarmBoard;
  } | null>(null);

  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const signal = useStore((state) => state.boardAutomationsChanged[roomId] ?? 0);
  const settings = snapshot?.roomId === roomId ? snapshot.settings : null;
  const poll = live && settings !== null && (settings.enabled || settings.tasks.length > 0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a manual refresh or a board change reloads the snapshot
  useEffect(() => {
    const lifetime = new AbortController();

    const load = () =>
      actions.swarm.board(roomId, lifetime.signal).then(
        (settings) => {
          if (lifetime.signal.aborted) return;

          setSnapshot({ roomId, settings });
          setError(null);
        },
        (failure: Error) => {
          if (!lifetime.signal.aborted) setError(failure.message);
        },
      );

    void load();

    const tick = poll
      ? window.setInterval(() => {
          if (!document.hidden) void load();
        }, 5_000)
      : undefined;

    return () => {
      lifetime.abort();
      window.clearInterval(tick);
    };
  }, [poll, refresh, roomId, signal]);

  return {
    settings,
    error,
    reload: () => setRefresh((previous) => previous + 1),
  };
}

export function SwarmBoardSettings({ roomId }: { readonly roomId: number }) {
  const { settings, error, reload } = useSwarmBoard(roomId);
  const headingId = useId();
  const [pending, setPending] = useState(false);

  const change = async (operation: () => Promise<SwarmBoard>) => {
    setPending(true);

    try {
      await operation();
      reload();
    } catch (failure) {
      toast({
        title: "Couldn't change managed execution",
        description: failure instanceof Error ? failure.message : "Try again.",
        tone: "danger",
      });
    } finally {
      setPending(false);
    }
  };

  return (
    <section className="automation-section" aria-labelledby={headingId}>
      <h3 id={headingId} className="post-section-title">
        Managed execution
      </h3>
      {settings?.canManage ? (
        <>
          <p className="automation-text">
            {settings.enabled
              ? "Enrolled agents can claim managed posts on this board."
              : "Managed execution is off."}
          </p>
          <Button
            variant="secondary"
            size="sm"
            disabled={pending}
            onClick={() => void change(() => actions.swarm.enable(roomId, !settings.enabled))}
          >
            {settings.enabled ? "Disable managed execution" : "Enable managed execution"}
          </Button>
          {settings.enrolledAgents.length > 0 ? (
            <ul>
              {settings.enrolledAgents.map((agent) => (
                <li key={agent.id}>
                  {agent.name}{" "}
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={pending}
                    aria-label={`Revoke ${agent.name}`}
                    onClick={() => void change(() => actions.swarm.enroll(roomId, agent.id, false))}
                  >
                    Revoke
                  </Button>
                </li>
              ))}
            </ul>
          ) : null}
          {settings.enabled && settings.eligibleAgents.length > 0 ? (
            <ul>
              {settings.eligibleAgents.map((agent) => (
                <li key={agent.id}>
                  {agent.name}{" "}
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={pending}
                    aria-label={`Enroll ${agent.name}`}
                    onClick={() => void change(() => actions.swarm.enroll(roomId, agent.id, true))}
                  >
                    Enroll
                  </Button>
                </li>
              ))}
            </ul>
          ) : null}
        </>
      ) : error ? (
        <Button variant="secondary" size="sm" onClick={reload}>
          Retry loading managed execution
        </Button>
      ) : null}
    </section>
  );
}
