import { useEffect, useState } from "react";
import type { WorkFacts } from "../../gen/WorkFacts.ts";
import type { Thread } from "../../store/model.ts";
import { useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Icon } from "../../ui/icons/icon.tsx";
import { SkeletonReveal } from "../../ui/skeleton.tsx";
import { Tabs } from "../../ui/tabs.tsx";
import { NextPage } from "../destinations/next-page.tsx";
import { PaneFrame, RoomName } from "../panes/pane-frame.tsx";
import { PaneEmpty, PaneError, PaneListSkeleton } from "../panes/pane-states.tsx";
import { usePaneNavigation } from "../panes/use-right-pane.ts";
import { RowAuthorAvatar, RowAuthorName } from "../people/user-card-trigger.tsx";
import { WorkLinks, WorkSummary } from "../work/work-facts.tsx";
import { PrivateGlyph } from "./private-thread.tsx";
import {
  lastReplyLabel,
  replyCountLabel,
  THREAD_STATUS_LABEL,
  threadTitle,
} from "./thread-format.ts";
import {
  EMPTY_TAB_TEXT,
  isThreadTab,
  THREAD_TABS,
  type ThreadTab,
  visibleThreads,
} from "./thread-list.ts";
import { useNow } from "./use-now.ts";
import "./threads.css";

/** The tab last picked, for the next time the pane opens in this tab. */
let lastTab: ThreadTab = "active";

/**
 * A tracked thread's links and run, under its row: beside the row's button rather than in it,
 * since they're links. (Its status and owner read in the row, over its button.)
 */
function ThreadRowLinks({ thread, work }: { readonly thread: Thread; readonly work: WorkFacts }) {
  if (work.links.length === 0 && work.runUrl === null) {
    return null;
  }

  return (
    <div className="thread-row-work">
      <WorkLinks
        links={work.links}
        runUrl={work.runUrl}
        label={`Links for ${threadTitle(thread)}`}
      />
    </div>
  );
}

export function ThreadRow({
  thread,
  onOpen,
}: {
  readonly thread: Thread;
  readonly onOpen: () => void;
}) {
  const now = useNow();
  const membership = useStore((state) => state.threadMemberships[thread.id] ?? null);
  const creator = useStore((state) => state.users[thread.creatorId]);
  const unread = membership?.unreadAt != null;
  const following = membership?.involvement === "everything";
  const creatorName = creator?.name ?? "Someone";

  const label = [
    thread.visibility === "private" ? "Private" : null,
    threadTitle(thread),
    unread ? "Unread" : null,
    creatorName,
    replyCountLabel(thread.replyCount),
    lastReplyLabel(thread.lastActivityAt, now),
    thread.status === "active" ? null : THREAD_STATUS_LABEL[thread.status],
    following ? "Following" : null,
  ]
    .filter((part) => part !== null)
    .join(", ");

  // The row's cover opens the thread; its starter's avatar and name above it open their card.
  return (
    <li>
      <div className="thread-row" data-unread={unread || undefined}>
        <button type="button" className="thread-row-cover" aria-label={label} onClick={onOpen} />
        <RowAuthorAvatar userId={thread.creatorId} size={32} />
        <span className="thread-row-main">
          <span className="thread-row-name">
            {thread.visibility === "private" ? <PrivateGlyph /> : null}
            <span className="thread-row-title">{threadTitle(thread)}</span>
            {unread ? <span className="thread-row-dot" aria-label="Unread" role="img" /> : null}
          </span>
          <span className="thread-row-meta">
            <RowAuthorName userId={thread.creatorId}>
              <span className="thread-row-author">{creatorName}</span>
            </RowAuthorName>
            <span aria-hidden="true">·</span>
            <span className="tabular">{replyCountLabel(thread.replyCount)}</span>
            <span aria-hidden="true">·</span>
            <time dateTime={thread.lastActivityAt}>
              {lastReplyLabel(thread.lastActivityAt, now)}
            </time>
          </span>
          {thread.work === null ? null : <WorkSummary facts={thread.work} />}
        </span>
        <span className="thread-row-tags">
          {thread.status === "active" ? null : (
            <span className="thread-status" data-status={thread.status}>
              <Icon name={thread.status === "locked" ? "lock" : "archive"} size={12} />
              {THREAD_STATUS_LABEL[thread.status]}
            </span>
          )}
          {following ? (
            <span className="thread-following-tag" title="Following">
              <Icon name="bell" size={12} />
              <span className="visually-hidden">Following</span>
            </span>
          ) : null}
        </span>
      </div>
      {thread.work === null ? null : <ThreadRowLinks thread={thread} work={thread.work} />}
    </li>
  );
}

/**
 * The Threads pane: the room's threads by tab (Active, Following, Closed, All), most recently
 * active first, each with its starter, reply count, last activity, status, unread dot and, for
 * a private thread (listed only to the people who can see it), a lock. More load as the end nears.
 * The list follows thread events live; choosing one opens it on top of the pane.
 */
export function ThreadsPane({ roomId }: { readonly roomId: number }) {
  const [tab, setTab] = useState<ThreadTab>(lastTab);
  const { openThread } = usePaneNavigation(roomId);
  const list = useStore((state) => state.roomThreads[roomId]);
  const threads = useStore((state) => state.threads);
  const memberships = useStore((state) => state.threadMemberships);
  const view = visibleThreads(tab, { roomId, list, threads, memberships });

  useEffect(() => {
    void actions.threads.list(roomId, tab).catch(() => undefined);
  }, [roomId, tab]);

  const choose = (value: string) => {
    if (isThreadTab(value)) {
      lastTab = value;
      setTab(value);
    }
  };

  const retry = () => void actions.threads.list(roomId, tab).catch(() => undefined);
  const loadMore = () => void actions.threads.loadMoreThreads(roomId).catch(() => undefined);

  return (
    <PaneFrame
      title="Threads"
      subtitle={<RoomName roomId={roomId} />}
      toolbar={<Tabs items={THREAD_TABS} value={tab} onValueChange={choose} label="Show threads" />}
    >
      {view.status === "error" && view.threads.length === 0 ? (
        <PaneError message="The threads couldn't be loaded." onRetry={retry} />
      ) : (
        <SkeletonReveal loading={view.status === "loading"} skeleton={<PaneListSkeleton />}>
          {view.threads.length === 0 ? (
            view.status === "loading" || view.more !== null ? null : (
              <PaneEmpty icon="thread" title="Nothing here" text={EMPTY_TAB_TEXT[tab]} />
            )
          ) : (
            <ul
              className="thread-list"
              aria-label={`${THREAD_TABS.find((t) => t.value === tab)?.label} threads`}
            >
              {view.threads.map((thread) => (
                <ThreadRow key={thread.id} thread={thread} onOpen={() => openThread(thread.id)} />
              ))}
            </ul>
          )}
          {view.more === null ? null : (
            <NextPage
              key={view.more.cursor}
              state={view.more.state}
              what="threads"
              root=".pane-body"
              onLoad={view.status === "error" ? retry : loadMore}
            />
          )}
        </SkeletonReveal>
      )}
    </PaneFrame>
  );
}
