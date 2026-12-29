import { type RefObject, useState } from "react";
import { useShallow } from "zustand/react/shallow";
import { type IgnoreSet, messageIgnored } from "../../store/ignores.ts";
import type { MessageDTO, User } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { useRunReveal } from "../messages/message-content.tsx";
import { mentionsViewer } from "../messages/message-mentions.ts";
import { identityOf } from "../people/agent-identity.ts";
import type { TimelineItem } from "../room/timeline-items.ts";

/** Fewer agent replies in a row than this all stay in view. */
const FOLD_FROM = 4;

type MessageItem = Extract<TimelineItem, { kind: "message" }>;

type AgentsItem = Extract<TimelineItem, { kind: "agents" }>;

const NO_REPLIES: ReadonlySet<number> = new Set();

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

interface Reader {
  readonly agents: ReadonlySet<number>;
  readonly viewerId: number | null;
  readonly ignores: IgnoreSet;
}

/** The agent replies that ask nothing of the reader: a poll, a mention or one still streaming does. */
function foldableReplies(
  rows: readonly TimelineItem[],
  { agents, viewerId, ignores }: Reader,
): ReadonlySet<number> {
  const foldable = new Set<number>();

  for (const row of rows) {
    if (
      row.kind === "message" &&
      agents.has(row.message.creatorId) &&
      !row.message.systemNote &&
      !row.message.streaming &&
      row.message.poll === null &&
      !mentionsViewer(row.message, viewerId) &&
      !messageIgnored(ignores, row.message)
    ) {
      foldable.add(row.message.id);
    }
  }

  return foldable;
}

/** The replies shown outside a fold; an open fold's rows still belong to its line. */
function unfoldedReplies(items: readonly TimelineItem[]): ReadonlySet<number> {
  const unfolded = new Set<number>();
  let behind = NO_REPLIES;

  for (const item of items) {
    if (item.kind === "agents") behind = new Set(item.messages.map((message) => message.id));
    else if (item.kind === "message" && !behind.has(item.message.id)) unfolded.add(item.message.id);
  }

  return unfolded;
}

interface FoldInput {
  readonly foldable: ReadonlySet<number>;
  /** Replies in view that a fold mustn't take: it ends before a run's first one. */
  readonly held: ReadonlySet<number>;
  /** Folded replies the reader opened. A fold is open while it holds any of them. */
  readonly revealed: ReadonlySet<number>;
  /** The permalinked reply, when it has to open the fold it's in. */
  readonly focusId: number | null;
  /** Leave a trailing run open while newer replies remain unloaded, so the bottom keeps moving away. */
  readonly keepTrailing?: boolean;
}

/** How many of a run's replies go behind its line. */
function foldedCount(run: readonly MessageItem[], held: ReadonlySet<number>): number {
  const kept = run.findIndex(({ message }) => held.has(message.id));
  const count = kept < 0 ? run.length - 1 : kept;

  return count < FOLD_FROM - 1 ? 0 : count;
}

/**
 * Folds each unbroken run of agent replies in a thread's rows down to its latest reply, under a
 * line that stands for the earlier ones. Any other row ends a run: a person's reply, a day, an
 * ignored line, a pending send.
 */
export function foldAgentReplies(
  rows: readonly TimelineItem[],
  { foldable, held, revealed, focusId, keepTrailing = false }: FoldInput,
): readonly TimelineItem[] {
  const items: TimelineItem[] = [];
  let run: MessageItem[] = [];

  const flush = (trailing: boolean) => {
    if (trailing && keepTrailing) {
      items.push(...run);
      run = [];

      return;
    }

    const count = foldedCount(run, held);
    const earlier = run.slice(0, count);
    const [latest, ...later] = run.slice(count);
    const [first, ...rest] = earlier;

    if (first === undefined || latest === undefined) {
      items.push(...run);
      run = [];

      return;
    }

    const open = earlier.some(({ message }) => revealed.has(message.id) || message.id === focusId);

    items.push({
      kind: "agents",
      key: `agents-${first.message.clientMessageId}`,
      messages: earlier.map((item) => item.message),
      revealed: open,
    });

    // The row under the line names its author, whoever wrote the one above.
    if (open) {
      items.push({ ...first, groupStart: true }, ...rest, latest, ...later);
    } else {
      items.push({ ...latest, groupStart: true }, ...later);
    }

    run = [];
  };

  for (let index = 0; index < rows.length; index++) {
    const row = rows[index];

    if (row === undefined) {
      continue;
    }

    if (row.kind === "message" && foldable.has(row.message.id)) {
      run.push(row);
    } else {
      const trailing = rows
        .slice(index)
        .every((candidate) => candidate.kind === "loading" || candidate.kind === "pending");

      flush(trailing);
      items.push(row);
    }
  }

  flush(true);

  return items;
}

interface AgentFoldsInput extends Omit<Reader, "agents"> {
  /** The thread's rows before folding; empty until it loads. */
  readonly rows: readonly TimelineItem[];
  readonly messages: Readonly<Record<number, MessageDTO>>;
  readonly focusMessageId: number | null;
  /** Newer replies still exist past the loaded window's end. */
  readonly hasNewer: boolean;
  /** Names the navigation, and the window placed on screen for it. */
  readonly navigation: string;
  readonly placement: string;
  /** The items on screen, and which of them have to stay for the reader's place not to move. */
  readonly shownRef: RefObject<readonly TimelineItem[]>;
  readonly heldRef: RefObject<() => ReadonlySet<number>>;
}

interface AgentFolds {
  readonly items: readonly TimelineItem[];
  readonly toggle: (fold: AgentsItem) => void;
}

/** A thread's rows with its runs of agent replies folded, and the toggle their lines call. */
export function useAgentFolds({
  rows,
  messages,
  viewerId,
  ignores,
  focusMessageId,
  hasNewer,
  navigation,
  placement,
  shownRef,
  heldRef,
}: AgentFoldsInput): AgentFolds {
  const agents = useStore(useShallow((state) => agentAuthors(messages, state.users)));
  const reveal = useRunReveal(focusMessageId, navigation);
  const foldable = foldableReplies(rows, { agents, viewerId, ignores });

  // What the reader is on is read from the screen as the rows or foldable set change, before the
  // change is drawn, and kept until the next: a fold never closes just because they looked or
  // clicked away.
  const members = `${hasNewer ? "1" : "0"}|${rows
    .map((row) =>
      row.kind === "message" && foldable.has(row.message.id) ? `f:${row.message.id}` : row.key,
    )
    .join()}`;

  const [hold, setHold] = useState({ members: "", held: NO_REPLIES });
  let { held } = hold;

  if (hold.members !== members) {
    const inPlace = heldRef.current();

    held = new Set([...unfoldedReplies(shownRef.current)].filter((id) => inPlace.has(id)));
    setHold({ members, held });
  }

  const fold = (focusId: number | null) =>
    foldAgentReplies(rows, {
      foldable,
      held,
      revealed: reveal.revealed,
      focusId,
      keepTrailing: hasNewer,
    });

  // A permalink opens the fold it lands in. One to a reply already in view leaves the folds alone,
  // then and when that reply is folded in its turn.
  const landing = `${navigation}:${placement}`;
  const [landed, setLanded] = useState({ landing: "", inView: false });
  let { inView } = landed;

  if (rows.length > 0 && landed.landing !== landing) {
    inView = fold(null).some(
      (item) => item.kind === "message" && item.message.id === focusMessageId,
    );
    setLanded({ landing, inView });
  }

  return {
    items: fold(inView ? null : reveal.focusId),
    toggle: (item) =>
      reveal.toggle(
        item.messages.map((message) => message.id),
        !item.revealed,
      ),
  };
}
