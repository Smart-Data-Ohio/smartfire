import { Link } from "@tanstack/react-router";
import type { BoardTag } from "../../gen/BoardTag.ts";
import { parseBoardSearch } from "../../lib/board-search.ts";
import { formatFull } from "../../lib/time.ts";
import { useStore } from "../../store/store.ts";
import { Icon } from "../../ui/icons/icon.tsx";
import {
  replyCountLabel,
  THREAD_STATUS_LABEL,
  threadTitle,
  timeAgo,
} from "../threads/thread-format.ts";
import { useNow } from "../threads/use-now.ts";
import { linkedLabel } from "./board-format.ts";
import { OwnerLine, StatusChip, TagList } from "./board-parts.tsx";
import { BoardSwarmBadge, useBoardSwarmTask } from "./swarm-board.tsx";
import { type CardDrag, useCardDrag } from "./use-board-drag.tsx";

interface PostProps {
  readonly roomId: number;
  readonly threadId: number;
  /** The post is open in the right pane. */
  readonly open: boolean;
  /** The tag filter, so the matching pill stands out. */
  readonly activeTag: string;
}

/** Locked or closed, beside the title (an active post says nothing). */
export function Lifecycle({ threadId }: { readonly threadId: number }) {
  const status = useStore((state) => state.threads[threadId]?.status ?? "active");

  if (status === "active") {
    return null;
  }

  return (
    <span className="board-lifecycle" data-status={status}>
      <Icon name={status === "locked" ? "lock" : "archive"} size={12} />
      {THREAD_STATUS_LABEL[status]}
    </span>
  );
}

const NO_TAGS: readonly BoardTag[] = [];

/** The board's curated tags, so a post's pills show their emoji and order. */
export function useCatalogTags(roomId: number): readonly BoardTag[] {
  return useStore((state) => state.boardTagCatalogs[roomId]?.tags ?? NO_TAGS);
}

export function useUnread(threadId: number): boolean {
  return useStore((state) => (state.threadMemberships[threadId]?.unreadAt ?? null) !== null);
}

/**
 * One post in the list, the forum row: title with its lifecycle and tags, then the owner, reply
 * and link counts and when it last moved; the status sits at the end. Opens in the right pane.
 */
export function PostRow({ roomId, threadId, open, activeTag }: PostProps) {
  const thread = useStore((state) => state.threads[threadId]);
  const unread = useUnread(threadId);
  const catalog = useCatalogTags(roomId);
  const now = useNow();

  if (thread === undefined || thread.work === null) {
    return null;
  }

  const work = thread.work;

  return (
    <li className="board-row-item" data-flip={threadId}>
      <Link
        to="/r/$roomId/t/$threadId"
        params={{ roomId, threadId }}
        search={parseBoardSearch}
        className="board-row"
        data-open={open || undefined}
        data-unread={unread || undefined}
        aria-current={open ? "true" : undefined}
      >
        <span className="board-row-main">
          <span className="board-row-head">
            {unread ? (
              <span
                className="board-unread-dot"
                // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the label names the whole graphic, including its children
                role="img"
                aria-label="Unread"
              />
            ) : null}
            <span className="board-row-title">{threadTitle(thread)}</span>
            <Lifecycle threadId={threadId} />
            <TagList tags={work.tags} active={activeTag} catalog={catalog} />
          </span>
          <span className="board-row-meta">
            <OwnerLine work={work} />
            <BoardSwarmBadge taskId={threadId} />
            <span className="board-meta-item tabular">{replyCountLabel(work.messageCount)}</span>
            {work.links.length > 0 ? (
              <span className="board-meta-item tabular">{linkedLabel(work.links.length)}</span>
            ) : null}
          </span>
        </span>
        <span className="board-row-side">
          <StatusChip status={work.status} />
          <span className="board-row-time" title={formatFull(thread.lastActivityAt)}>
            Updated {timeAgo(thread.lastActivityAt, now)}
          </span>
        </span>
      </Link>
    </li>
  );
}

interface CardProps extends PostProps {
  readonly drag?: CardDrag | undefined;
}

/** One post in a status column: a compact card with the title, tags, owner and counts. */
export function PostCard({ roomId, threadId, open, activeTag, drag }: CardProps) {
  const thread = useStore((state) => state.threads[threadId]);
  const unread = useUnread(threadId);
  const catalog = useCatalogTags(roomId);
  const now = useNow();
  const managed = useBoardSwarmTask(threadId) !== undefined;
  const { look, handle } = useCardDrag(managed ? undefined : drag, roomId, threadId);

  if (thread === undefined || thread.work === null) {
    return null;
  }

  const work = thread.work;

  return (
    <li className="board-card-item" data-flip={threadId} data-dragging={look}>
      <Link
        to="/r/$roomId/t/$threadId"
        params={{ roomId, threadId }}
        search={parseBoardSearch}
        className="board-card"
        data-open={open || undefined}
        data-unread={unread || undefined}
        aria-current={open ? "true" : undefined}
        {...handle}
      >
        <span className="board-card-head">
          {unread ? (
            <span
              className="board-unread-dot"
              // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the label names the whole graphic, including its children
              role="img"
              aria-label="Unread"
            />
          ) : null}
          <span className="board-card-title">{threadTitle(thread)}</span>
        </span>
        <Lifecycle threadId={threadId} />
        <BoardSwarmBadge taskId={threadId} />
        <TagList tags={work.tags} active={activeTag} catalog={catalog} />
        <span className="board-card-foot">
          <OwnerLine work={work} />
          <span className="board-card-counts">
            <span className="board-card-count tabular" title={replyCountLabel(work.messageCount)}>
              <Icon name="message-circle" size={12} />
              {work.messageCount}
            </span>
            {work.links.length > 0 ? (
              <span className="board-card-count tabular" title={linkedLabel(work.links.length)}>
                <Icon name="link" size={12} />
                {work.links.length}
              </span>
            ) : null}
            <span className="board-card-count">{timeAgo(thread.lastActivityAt, now)}</span>
          </span>
        </span>
      </Link>
    </li>
  );
}
