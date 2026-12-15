import { Link } from "@tanstack/react-router";
import { useEffect, useId, useState } from "react";
import type { SwarmBudget } from "../../gen/SwarmBudget.ts";
import type { SwarmBudgetInput } from "../../gen/SwarmBudgetInput.ts";
import type { SwarmTask } from "../../gen/SwarmTask.ts";
import { parseBoardSearch } from "../../lib/board-search.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { Button } from "../../ui/button.tsx";
import "./work.css";

interface TaskReference {
  readonly threadId: number;
  readonly name?: string;
}

function TaskLink({ roomId, task }: { readonly roomId: number; readonly task: TaskReference }) {
  return (
    <Link
      className="board-status"
      to="/r/$roomId/t/$threadId"
      params={{ roomId, threadId: task.threadId }}
      search={parseBoardSearch}
    >
      {task.name || `Task #${task.threadId}`}
    </Link>
  );
}

function TaskLinks({
  roomId,
  label,
  tasks,
}: {
  readonly roomId: number;
  readonly label: string;
  readonly tasks: readonly TaskReference[];
}) {
  if (tasks.length === 0) return null;

  return (
    <div className="work-swarm-actions">
      <strong>{label}</strong>
      {tasks.map((task) => (
        <TaskLink key={task.threadId} roomId={roomId} task={task} />
      ))}
    </div>
  );
}

function DependencyEditor({
  roomId,
  task,
  close,
  reload,
}: {
  readonly roomId: number;
  readonly task: SwarmTask;
  readonly close: () => void;
  readonly reload: () => void;
}) {
  const [selected, setSelected] = useState<readonly TaskReference[]>(task.blockedBy);
  const [candidates, setCandidates] = useState<SwarmTask[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  useEffect(() => {
    const lifetime = new AbortController();

    void actions.swarm.board(roomId, lifetime.signal).then(
      ({ tasks }) => setCandidates(tasks),
      (failure: Error) => {
        if (!lifetime.signal.aborted) setError(failure.message);
      },
    );

    return () => lifetime.abort();
  }, [roomId]);

  const save = async () => {
    setError(null);
    setPending(true);

    try {
      await actions.swarm.replaceDependencies(
        task.taskId,
        selected.map(({ threadId }) => threadId),
      );
      reload();
      close();
    } catch (failure) {
      const cycle = failure instanceof ActionError ? failure.fields.cyclePath : undefined;
      const message = failure instanceof Error ? failure.message : "Couldn't save dependencies";

      setError(
        cycle === undefined
          ? message
          : `${message}. ${cycle
              .map(
                (id) =>
                  candidates.find((candidate) => String(candidate.taskId) === id)?.name || `#${id}`,
              )
              .join(" → ")}`,
      );
    } finally {
      setPending(false);
    }
  };

  return (
    <form
      className="work-swarm-fields"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <label>
        Add predecessor{" "}
        <select
          value=""
          disabled={pending || selected.length >= 64}
          onChange={(event) => {
            const candidate = candidates.find(
              (entry) => String(entry.taskId) === event.target.value,
            );

            if (candidate !== undefined) {
              setSelected([...selected, { threadId: candidate.taskId, name: candidate.name }]);
            }
          }}
        >
          <option value="">Choose a managed task</option>
          {candidates
            .filter(
              (candidate) =>
                candidate.taskId !== task.taskId &&
                !selected.some(({ threadId }) => candidate.taskId === threadId),
            )
            .map((candidate) => (
              <option key={candidate.taskId} value={candidate.taskId}>
                {candidate.name}
              </option>
            ))}
        </select>
      </label>
      <div className="work-swarm-actions">
        {selected.map((entry) => (
          <Button
            key={entry.threadId}
            type="button"
            variant="secondary"
            size="sm"
            disabled={pending}
            onClick={() =>
              setSelected(selected.filter(({ threadId }) => threadId !== entry.threadId))
            }
          >
            Remove {entry.name || `#${entry.threadId}`}
          </Button>
        ))}
      </div>
      {error === null ? null : <p role="alert">{error}</p>}
      <div className="work-swarm-actions">
        <Button type="submit" size="sm" disabled={pending}>
          Save dependencies
        </Button>
        <Button type="button" variant="secondary" size="sm" disabled={pending} onClick={close}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

export function SwarmRelationships({
  roomId,
  task,
  canEdit,
  reload,
}: {
  readonly roomId: number;
  readonly task: SwarmTask;
  readonly canEdit: boolean;
  readonly reload: () => void;
}) {
  const [editing, setEditing] = useState(false);

  return (
    <div className="work-swarm-fields">
      <TaskLinks
        roomId={roomId}
        label="Blocked by"
        tasks={task.blockedBy.filter(({ satisfied }) => !satisfied)}
      />
      <TaskLinks
        roomId={roomId}
        label="Satisfied dependencies"
        tasks={task.blockedBy.filter(({ satisfied }) => satisfied)}
      />
      <TaskLinks
        roomId={roomId}
        label="Blocks"
        tasks={task.blocks.map((threadId) => ({ threadId }))}
      />
      {task.parentTaskId === null ? null : (
        <TaskLinks roomId={roomId} label="Parent task" tasks={[{ threadId: task.parentTaskId }]} />
      )}
      <TaskLinks
        roomId={roomId}
        label="Delegated tasks"
        tasks={task.childTaskIds.map((threadId) => ({ threadId }))}
      />
      {canEdit &&
        (editing ? (
          <DependencyEditor
            roomId={roomId}
            task={task}
            close={() => setEditing(false)}
            reload={reload}
          />
        ) : (
          <Button variant="secondary" size="sm" onClick={() => setEditing(true)}>
            Edit dependencies
          </Button>
        ))}
    </div>
  );
}

type BudgetDraft = Readonly<Record<keyof SwarmBudgetInput, string>>;

const BUDGET_FIELDS = [
  { key: "tokens", label: "Tokens (blank for unmetered)", minimum: 0 },
  { key: "wallSecs", label: "Wall seconds", minimum: 1 },
  { key: "messages", label: "Messages", minimum: 0 },
  { key: "hops", label: "Hops", minimum: 0 },
] satisfies ReadonlyArray<{ key: keyof BudgetDraft; label: string; minimum: number }>;

const DEFAULT_BUDGET = { tokens: "", wallSecs: "3600", messages: "24", hops: "4" };

export function useBudgetDraft(budget: SwarmBudget | null = null) {
  return useState<BudgetDraft>(() =>
    budget === null
      ? DEFAULT_BUDGET
      : {
          tokens: budget.tokens?.toString() ?? "",
          wallSecs: String(budget.wallSecs),
          messages: String(budget.messages),
          hops: String(budget.hops),
        },
  );
}

export function parseBudget(draft: BudgetDraft): SwarmBudgetInput | null {
  if (
    !BUDGET_FIELDS.every(({ key, minimum }) => {
      const value = draft[key];

      return (
        (key === "tokens" && value === "") ||
        (value !== "" && Number.isSafeInteger(Number(value)) && Number(value) >= minimum)
      );
    })
  )
    return null;

  return {
    tokens: draft.tokens === "" ? null : Number(draft.tokens),
    wallSecs: Number(draft.wallSecs),
    messages: Number(draft.messages),
    hops: Number(draft.hops),
  };
}

export function BudgetFields({
  value,
  onChange,
}: {
  readonly value: BudgetDraft;
  readonly onChange: (draft: BudgetDraft) => void;
}) {
  return (
    <div className="work-swarm-actions">
      {BUDGET_FIELDS.map(({ key, label, minimum }) => (
        <label key={key}>
          {label}{" "}
          <input
            type="number"
            min={minimum}
            step={1}
            value={value[key]}
            onChange={(event) => onChange({ ...value, [key]: event.target.value })}
          />
        </label>
      ))}
    </div>
  );
}

function BudgetMeter({
  label,
  total,
  left,
}: {
  readonly label: string;
  readonly total: number | null;
  readonly left: number | null;
}) {
  const id = useId();

  return (
    <div className="work-swarm-meter">
      <span id={id}>{label}</span>
      {total === null || left === null ? (
        <span>Unmetered</span>
      ) : (
        <>
          <progress aria-labelledby={id} value={total - left} max={Math.max(1, total)} />
          <span className="tabular">
            {left} of {total} left
          </span>
        </>
      )}
    </div>
  );
}

export function BudgetMeters({ budget }: { readonly budget: SwarmBudget }) {
  return (
    <div className="work-swarm-fields">
      <BudgetMeter label="Tokens" total={budget.tokens} left={budget.tokensLeft} />
      <BudgetMeter label="Wall seconds" total={budget.wallSecs} left={budget.wallSecsLeft} />
      <BudgetMeter label="Messages" total={budget.messages} left={budget.messagesLeft} />
      <BudgetMeter label="Hops" total={budget.hops} left={budget.hopsLeft} />
    </div>
  );
}

export function BudgetEditor({
  budget,
  pending,
  save,
}: {
  readonly budget: SwarmBudget | null;
  readonly pending: boolean;
  readonly save: (budget: SwarmBudgetInput) => void;
}) {
  const [draft, setDraft] = useBudgetDraft(budget);
  const input = parseBudget(draft);

  return (
    <details>
      <summary>Edit budget</summary>
      <form
        className="work-swarm-fields"
        onSubmit={(event) => {
          event.preventDefault();

          if (input !== null) save(input);
        }}
      >
        <BudgetFields value={draft} onChange={setDraft} />
        <Button type="submit" variant="secondary" size="sm" disabled={pending || input === null}>
          Save budget
        </Button>
      </form>
    </details>
  );
}
