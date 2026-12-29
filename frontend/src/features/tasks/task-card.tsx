import { Link } from "@tanstack/react-router";
import { type ReactNode, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { ActOnTask } from "../../gen/ActOnTask.ts";
import type { TaskActionKind } from "../../gen/TaskActionKind.ts";
import type { TaskDestination } from "../../gen/TaskDestination.ts";
import type { TaskItem } from "../../gen/TaskItem.ts";
import type { TaskSource } from "../../gen/TaskSource.ts";
import { formatFull } from "../../lib/time.ts";
import { Button } from "../../ui/button.tsx";
import { IconButton } from "../../ui/icon-button.tsx";
import { Tooltip } from "../../ui/tooltip.tsx";
import type { RowMotion } from "../destinations/list-motion.ts";
import { ListRow, onRowArrow } from "../destinations/list-row.tsx";
import { UNKNOWN_NAME, useUser } from "../people/people.ts";
import { RowAuthorAvatar, RowAuthorName } from "../people/user-card-trigger.tsx";
import { timeAgo } from "../threads/thread-format.ts";
import { chosenOptions, setTaskDraft, useTaskDraft } from "./task-drafts.ts";
import { chosenLabels, closureLabel, linkedText, unquotedSources } from "./task-format.ts";

/** Which neighbours an item can trade places with. */
export interface TaskReorder {
  readonly up: boolean;
  readonly down: boolean;
  readonly onMove: (step: "up" | "down") => void;
}

interface TaskCardProps {
  readonly item: TaskItem;
  readonly now: number;
  readonly motion: RowMotion;
  /** Only in the viewer's own order. */
  readonly reorder: TaskReorder | null;
  readonly onSeen: (taskId: number) => void;
  /** Resolves once it's settled, either way. */
  readonly onAct: (item: TaskItem, request: ActOnTask) => Promise<void>;
}

function AuthorName({ userId }: { readonly userId: number }) {
  const name = useUser(userId)?.name ?? UNKNOWN_NAME;

  return (
    <RowAuthorName userId={userId}>
      <span className="task-author">{name}</span>
    </RowAuthorName>
  );
}

function Time({ at, now }: { readonly at: string; readonly now: number }) {
  return (
    <Tooltip content={formatFull(at)} describe={false}>
      <time dateTime={at}>{timeAgo(at, now)}</time>
    </Tooltip>
  );
}

/** A link to a message where it was posted. */
function MessageLink({
  roomId,
  threadId,
  messageId,
  children,
}: {
  readonly roomId: number;
  readonly threadId: number | null;
  readonly messageId: number;
  readonly children: ReactNode;
}) {
  return threadId === null ? (
    <Link
      to="/r/$roomId/m/$messageId"
      params={{ roomId, messageId }}
      className="task-link"
      preload={false}
    >
      {children}
    </Link>
  ) : (
    <Link
      to="/r/$roomId/t/$threadId"
      params={{ roomId, threadId }}
      search={{ m: messageId }}
      className="task-link"
      preload={false}
    >
      {children}
    </Link>
  );
}

/** Where an answer goes. */
function Place({ destination }: { readonly destination: TaskDestination }) {
  const { kind, available, roomId, roomName, threadId, messageId } = destination;

  if (!available) {
    return <span className="task-lost">Conversation unavailable</span>;
  }

  if (roomId === null) {
    return <span>Direct message</span>;
  }

  if (kind === "thread" && messageId !== null) {
    return (
      <MessageLink roomId={roomId} threadId={threadId} messageId={messageId}>
        {`${roomName ?? ""} › Thread`}
      </MessageLink>
    );
  }

  return (
    <Link to="/r/$roomId" params={{ roomId }} className="task-link" preload={false}>
      {kind === "dm" ? "Direct message" : roomName}
    </Link>
  );
}

function PlainText({ text }: { readonly text: string }) {
  return (
    <p className="task-text">
      {linkedText(text).map((part, index) =>
        part.href === null ? (
          part.text
        ) : (
          // oxlint-disable-next-line react/no-array-index-key -- parts of one fixed text
          <a key={index} href={part.href} target="_blank" rel="noopener noreferrer">
            {part.text}
          </a>
        ),
      )}
    </p>
  );
}

function Quote({ source, now }: { readonly source: TaskSource | undefined; readonly now: number }) {
  const preview = source?.preview ?? null;

  if (source === undefined || preview === null) {
    return (
      <p className="task-quote" data-unavailable="">
        Message unavailable
      </p>
    );
  }

  return (
    <figure className="task-quote">
      <figcaption className="task-meta">
        <AuthorName userId={preview.creatorId} />
        <span aria-hidden="true">·</span>
        <MessageLink
          roomId={preview.roomId}
          threadId={preview.threadId}
          messageId={source.messageId}
        >
          {preview.roomName}
        </MessageLink>
        <span aria-hidden="true">·</span>
        <Time at={preview.createdAt} now={now} />
      </figcaption>
      <blockquote className="task-quote-body">{preview.body}</blockquote>
    </figure>
  );
}

/** The agent's text and quotes in its order, then whatever else it cites. */
function Content({ item, now }: { readonly item: TaskItem; readonly now: number }) {
  const sourceOf = (messageId: number) =>
    item.sources.find((source) => source.messageId === messageId);

  return (
    <>
      {item.description === null ? null : <PlainText text={item.description} />}
      {item.blocks.map((block, index) =>
        block.type === "text" ? (
          // oxlint-disable-next-line react/no-array-index-key -- blocks have only their order
          <PlainText key={index} text={block.text} />
        ) : (
          // oxlint-disable-next-line react/no-array-index-key -- a message may be quoted twice
          <Quote key={index} source={sourceOf(block.messageId)} now={now} />
        ),
      )}
      {unquotedSources(item).map((source) => (
        <Quote key={source.messageId} source={source} now={now} />
      ))}
    </>
  );
}

interface AnswerFormProps {
  readonly item: TaskItem;
  readonly onAct: TaskCardProps["onAct"];
}

/** The choices and a reply, then what to do with the item. */
function AnswerForm({ item, onAct }: AnswerFormProps) {
  const id = useId();
  const draft = useTaskDraft(item);
  const [busy, setBusy] = useState<TaskActionKind | null>(null);
  const chosen = chosenOptions(item, draft);
  const body = draft.body.trim();
  const available = item.destination.available;
  const answerable = available && (chosen.length > 0 || body !== "");

  const choose = (optionId: string) => {
    const others = item.multiple ? chosen.filter((each) => each !== optionId) : [];

    // Choosing it again takes it back, for a radio too: the reply alone is an answer.
    const optionIds = chosen.includes(optionId) ? others : [...others, optionId];

    setTaskDraft(item.id, { ...draft, optionIds });
  };

  const act = async (action: TaskActionKind) => {
    if (busy !== null || (action === "answer" && !answerable)) {
      return;
    }

    setBusy(action);

    await onAct(
      item,
      action === "answer"
        ? { action, version: item.version, optionIds: [...chosen], body: draft.body }
        : { action, version: item.version },
    );

    setBusy(null);
  };

  return (
    <form
      className="task-form"
      onSubmit={(event) => {
        event.preventDefault();
        void act("answer");
      }}
    >
      {item.options.length === 0 ? null : (
        <fieldset className="task-options" disabled={!available}>
          <legend className="visually-hidden">{item.title}</legend>
          {item.options.map((option) => (
            <label key={option.id} className="task-option">
              <input
                type={item.multiple ? "checkbox" : "radio"}
                name={id}
                checked={chosen.includes(option.id)}
                onChange={() => choose(option.id)}
                onClick={() => {
                  if (!item.multiple && chosen.includes(option.id)) {
                    choose(option.id);
                  }
                }}
              />
              <span>{option.label}</span>
            </label>
          ))}
        </fieldset>
      )}
      <textarea
        className="input task-reply"
        aria-label={`Reply to ${item.title}`}
        placeholder="Reply"
        rows={2}
        disabled={!available}
        value={draft.body}
        onChange={(event) => setTaskDraft(item.id, { ...draft, body: event.currentTarget.value })}
        onKeyDown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void act("answer");
          }
        }}
      />
      <div className="task-buttons">
        <Button
          type="submit"
          variant="primary"
          size="sm"
          icon="send"
          loading={busy === "answer"}
          disabled={!answerable || (busy !== null && busy !== "answer")}
        >
          Answer
        </Button>
        <Button
          size="sm"
          icon="check"
          loading={busy === "done"}
          disabled={busy !== null && busy !== "done"}
          onClick={() => void act("done")}
        >
          Done
        </Button>
        <Button
          variant="ghost"
          size="sm"
          icon="x"
          loading={busy === "dismiss"}
          disabled={busy !== null && busy !== "dismiss"}
          onClick={() => void act("dismiss")}
        >
          Dismiss
        </Button>
      </div>
    </form>
  );
}

/** What became of a closed item, and the way back. */
function Outcome({ item, onAct }: AnswerFormProps) {
  const [busy, setBusy] = useState(false);
  const labels = chosenLabels(item);
  const body = item.answer?.body ?? null;
  const message = item.answer?.message ?? null;

  const restore = async () => {
    setBusy(true);
    await onAct(item, { action: "restore", version: item.version });
    setBusy(false);
  };

  return (
    <div className="task-outcome">
      {labels.length === 0 ? null : (
        <ul className="task-chosen">
          {labels.map((label) => (
            <li key={label}>{label}</li>
          ))}
        </ul>
      )}
      {body === null ? null : <PlainText text={body} />}
      <div className="task-buttons">
        <Button size="sm" icon="undo-2" loading={busy} onClick={() => void restore()}>
          Restore
        </Button>
        {message === null ? null : (
          <MessageLink roomId={message.roomId} threadId={message.threadId} messageId={message.id}>
            View answer
          </MessageLink>
        )}
      </div>
    </div>
  );
}

function MoveButtons({ up, down, onMove }: TaskReorder) {
  const upRef = useRef<HTMLButtonElement>(null);
  const downRef = useRef<HTMLButtonElement>(null);

  // At either end the button pressed turns off: focus goes to the one still working.
  useLayoutEffect(() => {
    if (!up && document.activeElement === upRef.current) {
      downRef.current?.focus();
    } else if (!down && document.activeElement === downRef.current) {
      upRef.current?.focus();
    }
  }, [up, down]);

  return (
    <div className="task-move">
      <IconButton
        ref={upRef}
        icon="arrow-up"
        label="Move up"
        size="sm"
        disabled={!up}
        onClick={() => onMove("up")}
      />
      <IconButton
        ref={downRef}
        icon="arrow-down"
        label="Move down"
        size="sm"
        disabled={!down}
        onClick={() => onMove("down")}
      />
    </div>
  );
}

/** Calls `onSeen` once the heading of an unread item is in view. */
function useSeen(item: TaskItem, onSeen: (taskId: number) => void) {
  const ref = useRef<HTMLHeadingElement>(null);
  const { id, unread } = item;

  useEffect(() => {
    const heading = ref.current;

    if (!unread || heading === null) {
      return;
    }

    if (!("IntersectionObserver" in window)) {
      onSeen(id);

      return;
    }

    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        observer.disconnect();
        onSeen(id);
      }
    });

    observer.observe(heading);

    return () => observer.disconnect();
  }, [id, unread, onSeen]);

  return ref;
}

/** One thing an agent asks: what it says and quotes, and the answer or what became of it. */
export function TaskCard({ item, now, motion, reorder, onSeen, onAct }: TaskCardProps) {
  const titleId = useId();
  const titleRef = useSeen(item, onSeen);
  const closed = item.closureReason;

  return (
    <ListRow motion={motion} state={item.unread ? "unread" : undefined} onKeyDown={onRowArrow}>
      <article className="task-card" aria-labelledby={titleId}>
        <header className="task-head">
          <RowAuthorAvatar userId={item.agentUserId} />
          <div className="task-main">
            <div className="task-meta">
              <AuthorName userId={item.agentUserId} />
              <span aria-hidden="true">·</span>
              <Place destination={item.destination} />
              <span aria-hidden="true">·</span>
              <Time at={item.closedAt ?? item.createdAt} now={now} />
            </div>
            {/* The row's main element: arrows and row focus land here. */}
            <h3 ref={titleRef} id={titleId} className="task-title list-row-open" tabIndex={-1}>
              {item.unread ? (
                <span className="task-dot">
                  <span className="visually-hidden">New</span>
                </span>
              ) : null}
              {item.title}
            </h3>
          </div>
          {closed === null ? null : (
            <span className="task-chip" data-reason={closed}>
              {closureLabel(closed)}
            </span>
          )}
          {reorder === null ? null : <MoveButtons {...reorder} />}
        </header>
        <Content item={item} now={now} />
        {item.state === "open" ? (
          <AnswerForm item={item} onAct={onAct} />
        ) : (
          <Outcome item={item} onAct={onAct} />
        )}
      </article>
    </ListRow>
  );
}
