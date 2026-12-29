import { useShallow } from "zustand/react/shallow";
import { type IgnoreSet, messageIgnored } from "../../store/ignores.ts";
import type { MessageDTO, User } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { mentionsViewer } from "../messages/message-mentions.ts";
import { identityOf } from "../people/agent-identity.ts";
import type { TimelineItem } from "../room/timeline-items.ts";

/** Fewer agent replies in a row than this all stay in view. */
const FOLD_FROM = 4;

type MessageItem = Extract<TimelineItem, { kind: "message" }>;

/** Which of `messages`' authors are agents or bots; someone not loaded yet counts as a person. */
function agentAuthors(
  messages: Readonly<Record<number, MessageDTO>>,
  users: Readonly<Record<number, User>>,
): ReadonlySet<number> {
  return new Set(
    Object.values(messages)
      .map((message) => message.creatorId)
      .filter((id) => identityOf(users[id]).kind !== "person"),
  );
}

/** {@link agentAuthors} from the store; the set changes only when its members do. */
export function useAgentAuthors(
  messages: Readonly<Record<number, MessageDTO>>,
): ReadonlySet<number> {
  return useStore(useShallow((state) => agentAuthors(messages, state.users)));
}

interface FoldInput {
  readonly agents: ReadonlySet<number>;
  readonly viewerId: number | null;
  readonly ignores: IgnoreSet;
  /** Folded replies the reader opened. A run is open while it holds any of them. */
  readonly revealed: ReadonlySet<number>;
  /** The permalinked reply, whose run opens so the link lands on it. */
  readonly focusId: number | null;
}

function foldable(message: MessageDTO, { agents, viewerId, ignores }: FoldInput): boolean {
  return (
    agents.has(message.creatorId) &&
    !message.systemNote &&
    !message.streaming &&
    !mentionsViewer(message, viewerId) &&
    !messageIgnored(ignores, message)
  );
}

/**
 * Folds each unbroken run of agent replies in a thread's rows down to its latest reply, under a
 * line that stands for the earlier ones. Any other row ends a run: a person's reply, a day, an
 * ignored line, a pending send.
 */
export function foldAgentReplies(
  items: readonly TimelineItem[],
  input: FoldInput,
): readonly TimelineItem[] {
  const rows: TimelineItem[] = [];
  let run: MessageItem[] = [];

  const flush = () => {
    const earlier = run.slice(0, -1);
    const [first, ...rest] = earlier;
    const latest = run.at(-1);

    if (run.length < FOLD_FROM || first === undefined || latest === undefined) {
      rows.push(...run);
      run = [];

      return;
    }

    const revealed = earlier.some(
      ({ message }) => input.revealed.has(message.id) || message.id === input.focusId,
    );

    rows.push({
      kind: "agents",
      key: `agents-${first.message.clientMessageId}`,
      messages: earlier.map((item) => item.message),
      revealed,
    });

    // The row under the line names its author, whoever wrote the one above.
    if (revealed) {
      rows.push({ ...first, groupStart: true }, ...rest, latest);
    } else {
      rows.push({ ...latest, groupStart: true });
    }

    run = [];
  };

  for (const item of items) {
    if (item.kind === "message" && foldable(item.message, input)) {
      run.push(item);
    } else {
      flush();
      rows.push(item);
    }
  }

  flush();

  return rows;
}
