import { useLocation } from "@tanstack/react-router";
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { VList, type VListHandle } from "virtua";
import { toMillis } from "../../lib/time.ts";
import type { MessageDTO, PendingMessage } from "../../store/model.ts";
import { emptyTimeline } from "../../store/state.ts";
import { useMessagesIn, useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { Icon } from "../../ui/icons/icon.tsx";
import { Skeleton, SkeletonReveal } from "../../ui/skeleton.tsx";
import { useCardsChunkLoaded } from "../cards/card-slot.tsx";
import { useListEdges } from "../messages/list-edges.ts";
import { IgnoredGate, IgnoredNotice, useRunReveal } from "../messages/message-content.tsx";
import { mentionsViewer } from "../messages/message-mentions.ts";
import { useToday } from "../messages/use-today.ts";
import { rowsMeasured, useViewportAnchor } from "../messages/viewport-anchor.ts";
import { PaneError } from "../panes/pane-states.tsx";
import { DayDivider } from "../room/dividers.tsx";
import { useFollowPosted } from "../room/follow-posted.ts";
import { MessageRow, PendingRow } from "../room/message-row.tsx";
import {
  type CommittedEdges,
  firstMessageKey,
  prepended,
  type TimelineItem,
  timelineItems,
} from "../room/timeline-items.ts";
import { AgentFold } from "./agent-fold.tsx";
import { useAgentFolds } from "./agent-folds.ts";
import { replyCountLabel } from "./thread-format.ts";

export const REPLIES_FAILED = "These replies couldn't be loaded.";

/** Fetch the next page when this close to an edge. */
const PAGE_AHEAD = 600;

/** A reply that arrived less than this ago, after the pane opened, rises in. */
const LIVE_WINDOW_MS = 8000;

/** Pages a thread whose replies fold away loads without its reader asking; they ask for more. */
const MAX_AUTO_LOAD_PAGES = 2;

const NO_PENDING: readonly string[] = [];

/** A board post's top: its work, then the discussion rule ("No messages yet…" while empty). */
function PostIntro({
  intro,
  replyCount,
}: {
  readonly intro: ReactNode;
  readonly replyCount: number;
}) {
  return (
    <div className="thread-parent thread-post-intro">
      {intro}
      <div className="thread-replies-rule">
        <span className="thread-replies-label tabular">
          {replyCount === 0
            ? "No messages yet. Start the discussion below."
            : `Discussion · ${replyCountLabel(replyCount)}`}
        </span>
      </div>
    </div>
  );
}

/** The root message on top of the thread, then the "N replies" rule. */
function ThreadParent({
  parent,
  replyCount,
  viewerId,
  onNavigate,
}: {
  readonly parent: MessageDTO | null;
  readonly replyCount: number;
  readonly viewerId: number | null;
  readonly onNavigate: (allowEnd: boolean) => void;
}) {
  return (
    <div className="thread-parent">
      {parent === null ? (
        <p className="thread-parent-gone">
          <Icon name="trash" size={14} />
          The original message was deleted.
        </p>
      ) : (
        <IgnoredGate message={parent}>
          <MessageRow
            message={parent}
            groupStart
            mentionsMe={mentionsViewer(parent, viewerId)}
            focused={false}
            live={false}
            inThread
            onNavigate={onNavigate}
          />
        </IgnoredGate>
      )}
      <div className="thread-replies-rule">
        <span className="thread-replies-label tabular">
          {replyCount === 0 ? "No replies yet" : replyCountLabel(replyCount)}
        </span>
      </div>
    </div>
  );
}

/** Placeholder for the parent and a few replies while the thread loads. */
export function ThreadSkeleton() {
  return (
    <div className="thread-skeleton">
      {[82, 46, 64, 38].map((width, index) => (
        // The widths are distinct, so each one names its row.
        <div key={width} className="thread-skeleton-row">
          <Skeleton width={32} height={32} radius="md" />
          <div className="thread-skeleton-lines">
            <Skeleton width={index === 0 ? 132 : 96} height={11} />
            <Skeleton width={`${width}%`} height={11} />
            {index === 0 ? <Skeleton width="58%" height={11} /> : null}
          </div>
        </div>
      ))}
    </div>
  );
}

interface ThreadTimelineProps {
  readonly threadId: number;
  readonly parent: MessageDTO | null;
  readonly replyCount: number;
  /** The header has loaded; until then the skeleton shows. */
  readonly ready: boolean;
  /** A reply's permalink: placed in view and highlighted instead of opening at the newest. */
  readonly focusMessageId: number | null;
  /** In place of the parent message: a board post's work (posts have no parent). */
  readonly intro?: ReactNode;
}

/**
 * Brings in the replies before the window: under a post's work, or on top of a folded thread that
 * has loaded all it does by itself.
 */
function EarlierReplies({
  hidden,
  onLoad,
}: {
  readonly hidden: number;
  readonly onLoad: () => void;
}) {
  return (
    <div className="thread-earlier">
      <Button variant="ghost" size="sm" icon="chevron-down" onClick={onLoad}>
        {hidden > 0
          ? `Show ${hidden} earlier ${hidden === 1 ? "reply" : "replies"}`
          : "Show earlier replies"}
      </Button>
    </div>
  );
}

/**
 * A thread's conversation on virtua, the room timeline's approach in a narrower column: the
 * parent message at the start of history with the reply count under it, then the replies grouped
 * by author with day dividers, pending replies after them. It opens at the newest reply, pages at
 * either edge without jumping, and keeps new replies in view while you're at the bottom.
 */
export function ThreadTimeline({
  threadId,
  parent,
  replyCount,
  ready,
  focusMessageId,
  intro,
}: ThreadTimelineProps) {
  const timeline = useStore((state) => state.threadTimelines[threadId] ?? emptyTimeline);
  const messages = useMessagesIn(timeline.ids);
  const pendingIds = useStore((state) => state.pendingByThread[threadId] ?? NO_PENDING);
  const pendingById = useStore((state) => state.pending);
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? null);
  const [openedAt] = useState(() => Date.now());
  const listRef = useRef<VListHandle | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [placed, setPlaced] = useState<string | null>(null);

  const committedRef = useRef<CommittedEdges & { readonly last: string | null }>({
    first: null,
    firstMessage: null,
    last: null,
  });

  /** The reader has scrolled or pressed something since the last older page they asked for. */
  const readerMovedRef = useRef(false);
  const shownRef = useRef<readonly TimelineItem[]>([]);
  const heldRef = useRef<() => ReadonlySet<number>>(() => new Set());

  const pending = pendingIds.flatMap((id): PendingMessage[] => {
    const entry = pendingById[id];

    return entry === undefined ? [] : [entry];
  });

  const today = useToday();
  const loaded = ready && timeline.status === "ready";
  const introFirst = intro !== undefined;

  const navigation = useLocation({
    select: (location) => location.state.__TSR_key ?? location.href,
  });

  const reveal = useRunReveal(focusMessageId, navigation);
  const ignores = useStore((state) => state.ignores);
  const placement = `${timeline.generation}:${focusMessageId ?? ""}`;

  // Where the window started each time a folded thread loaded the page before it by itself.
  const [autoLoads, setAutoLoads] = useState<{
    readonly threadId: number;
    readonly from: readonly number[];
  }>({ threadId, from: [] });

  if (autoLoads.threadId !== threadId) setAutoLoads({ threadId, from: [] });

  const autoLoadsDone =
    timeline.before !== null &&
    (autoLoads.from.length >= MAX_AUTO_LOAD_PAGES || autoLoads.from.includes(timeline.before));

  const { items, toggle: toggleFold } = useAgentFolds({
    rows: loaded
      ? timelineItems({
          timeline,
          messages,
          pending,
          now: today,
          introFirst,
          offerEarlier: introFirst || autoLoadsDone,
          revealed: reveal.revealed,
          focusId: reveal.focusId,
          ignores,
        })
      : [],
    messages,
    viewerId,
    ignores,
    focusMessageId,
    hasNewer: timeline.after !== null,
    navigation,
    placement,
    shownRef,
    heldRef,
  });

  useListEdges(containerRef, listRef, items);
  const firstKey = items[0]?.key ?? null;
  const lastKey = items.findLast((item) => item.kind !== "loading")?.key ?? null;
  const shift = prepended(items, committedRef.current);
  const cardsLoaded = useCardsChunkLoaded();

  const focusIndex =
    focusMessageId === null
      ? -1
      : items.findIndex((item) => item.kind === "message" && item.message.id === focusMessageId);

  const {
    capture: captureAnchor,
    settle: settleAnchor,
    place: placeAnchor,
    isPlacing,
    canFollow,
    followEnd,
    takeControl,
    keepMounted,
    heldMessages,
  } = useViewportAnchor({
    containerRef,
    listRef,
    items,
    placement,
    placed: loaded && placed === placement,
    cardsLoaded,
    parentId: parent?.id ?? null,
    shifted: shift && !introFirst,
    onTakeControl: () => {
      readerMovedRef.current = true;
    },
  });

  useLayoutEffect(() => {
    shownRef.current = items;
    heldRef.current = heldMessages;
  });

  // Place each loaded window on its permalink, a post's work, or the newest reply.
  // oxlint-disable-next-line react/exhaustive-deps -- the placement guard permits one update per loaded window
  useLayoutEffect(() => {
    const list = listRef.current;

    if (!loaded || list === null || items.length === 0 || placed === placement) {
      return;
    }

    setPlaced(placement);
    const viewport = containerRef.current?.querySelector<HTMLElement>('[role="log"]');

    if (viewport) viewport.dataset.scrollSettled = "false";

    if (focusIndex >= 0) {
      placeAnchor(focusIndex, { align: "center" });
    } else if (intro !== undefined) {
      // A board post opens at its work, as the classic post page does; the discussion follows.
      placeAnchor(0, { align: "start", follow: false });
    } else {
      placeAnchor(items.length - 1, { align: "end" });
    }
  });

  // Follow new replies at the bottom (always your own).
  useLayoutEffect(() => {
    const previous = committedRef.current;
    const appended = previous.last !== null && lastKey !== previous.last && !shift;

    committedRef.current = {
      first: firstKey,
      firstMessage: firstMessageKey(items),
      last: lastKey,
    };

    if (
      appended &&
      placed === placement &&
      !isPlacing() &&
      (canFollow() || items.at(-1)?.kind === "pending")
    ) {
      followEnd();

      listRef.current?.scrollToIndex(items.length - 1, { align: "end" });
    }
  });

  useFollowPosted(`thread:${threadId}`, items, listRef, followEnd);

  /** The next newer replies, when the view is within `PAGE_AHEAD` of a window short of the latest. */
  const loadNewerNear = (distance: number) => {
    if (distance < PAGE_AHEAD && timeline.after !== null && !timeline.loadingNewer) {
      void actions.threads.loadNewer(threadId);
    }
  };

  // As the room's timeline: a resync that leaves the window short of the latest reply, with the
  // reader at its end, pages on without waiting for a scroll.
  useEffect(() => {
    const list = listRef.current;

    if (loaded && list !== null && timeline.after !== null) {
      loadNewerNear(list.scrollSize - list.scrollOffset - list.viewportSize);
    }
    // oxlint-disable-next-line react/exhaustive-deps -- when the window's end moves, not on every render
  }, [loaded, timeline.after]);

  const hasFolded = items.some((item) => item.kind === "agents" && !item.revealed);

  /** Where the window starts, while the thread may still load what comes before by itself. */
  const autoLoadsBefore =
    hasFolded && !introFirst && !autoLoadsDone && !timeline.loadingOlder ? timeline.before : null;

  const autoLoadOlder = useCallback(
    (before: number) => {
      void actions.threads.loadOlder(threadId);
      setAutoLoads(({ from }) => ({
        threadId,
        from: from.includes(before) ? from : [...from, before],
      }));
    },
    [threadId],
  );

  useLayoutEffect(() => {
    readerMovedRef.current = false;
  }, [threadId]);

  // A folded window can be shorter than the view, where no scroll asks for the replies before it.
  useEffect(() => {
    const viewport = containerRef.current?.querySelector<HTMLElement>('[role="log"]');
    const content = viewport?.firstElementChild;

    if (autoLoadsBefore === null || !viewport || !content) {
      return;
    }

    let frame = 0;

    const fill = () => {
      cancelAnimationFrame(frame);

      if (viewport.clientHeight === 0) {
        return;
      }

      // Until a row is measured the list counts a guess at its height.
      if (!rowsMeasured(viewport)) {
        frame = requestAnimationFrame(fill);

        return;
      }

      if (viewport.scrollHeight <= viewport.clientHeight) {
        resizes.disconnect();
        autoLoadOlder(autoLoadsBefore);
      }
    };

    const resizes = new ResizeObserver(fill);

    resizes.observe(viewport);
    resizes.observe(content);

    return () => {
      cancelAnimationFrame(frame);
      resizes.disconnect();
    };
  }, [autoLoadsBefore, autoLoadOlder]);

  const onScroll = (offset: number) => {
    const list = listRef.current;

    if (list === null) {
      return;
    }

    const distance = list.scrollSize - offset - list.viewportSize;

    captureAnchor();

    // A post's work leads its pane and earlier replies load on request, under it.
    if (!introFirst && offset < PAGE_AHEAD && timeline.before !== null && !timeline.loadingOlder) {
      // A page that folds away leaves the view as near the top as it was, and its landing scrolls
      // the list: without the reader, that would go on to the thread's start.
      if (!hasFolded || readerMovedRef.current) {
        readerMovedRef.current = false;
        void actions.threads.loadOlder(threadId);
      } else if (autoLoadsBefore !== null) {
        autoLoadOlder(autoLoadsBefore);
      }
    }

    loadNewerNear(distance);
  };

  const renderItem = (item: TimelineItem) => {
    switch (item.kind) {
      case "intro":
        return intro === undefined ? (
          <ThreadParent
            key={item.key}
            parent={parent}
            replyCount={replyCount}
            viewerId={viewerId}
            onNavigate={takeControl}
          />
        ) : (
          <PostIntro key={item.key} intro={intro} replyCount={replyCount} />
        );
      case "earlier":
        return (
          <EarlierReplies
            key={item.key}
            hidden={timeline.after === null ? replyCount - timeline.ids.length : 0}
            onLoad={() => {
              readerMovedRef.current = false;
              void actions.threads.loadOlder(threadId);
            }}
          />
        );
      case "loading":
        return (
          <div key={item.key} className="timeline-loading" role="status">
            <Spinner label="Loading replies" />
          </div>
        );
      case "day":
        return <DayDivider key={item.key} label={item.label} />;
      case "unread":
        // Threads keep no read position, so this never comes; an empty row keeps the switch whole.
        return <div key={item.key} />;
      case "ignored":
        return (
          <IgnoredNotice
            key={item.key}
            count={item.ids.length}
            revealed={item.revealed}
            onToggle={() => reveal.toggle(item.ids, !item.revealed)}
          />
        );
      case "agents":
        return (
          <AgentFold
            key={item.key}
            messages={item.messages}
            revealed={item.revealed}
            onToggle={() => {
              // Opened, the view stays on the replies; folded, it may be at the end again.
              takeControl(item.revealed);
              toggleFold(item);
            }}
            onNavigate={takeControl}
          />
        );
      case "pending":
        return <PendingRow key={item.key} pending={item.pending} groupStart={item.groupStart} />;
      case "message": {
        const created = toMillis(item.message.createdAt);

        return (
          <MessageRow
            key={item.key}
            message={item.message}
            groupStart={item.groupStart}
            mentionsMe={mentionsViewer(item.message, viewerId)}
            focused={item.message.id === focusMessageId}
            live={created > openedAt && Date.now() - created < LIVE_WINDOW_MS}
            inThread
            onNavigate={takeControl}
          />
        );
      }
    }
  };

  // The header loaded but the replies didn't (a resync after a failed open, say): say so, with a
  // way to try again, instead of a skeleton that never resolves.
  if (ready && timeline.status === "error") {
    return (
      <div className="thread-timeline" ref={containerRef}>
        {intro}
        <PaneError
          message={REPLIES_FAILED}
          onRetry={() =>
            void actions.threads.reload(threadId, focusMessageId).catch(() => undefined)
          }
        />
      </div>
    );
  }

  return (
    <div className="thread-timeline" ref={containerRef}>
      <SkeletonReveal loading={!loaded} skeleton={<ThreadSkeleton />}>
        {loaded ? (
          <VList
            ref={listRef}
            className="thread-timeline-list"
            // Earlier replies open under a post's work, where the reader asked for them.
            shift={shift && !introFirst}
            bufferSize={400}
            keepMounted={keepMounted}
            onScroll={onScroll}
            onScrollCapture={(event) => {
              if (event.target === event.currentTarget)
                event.currentTarget.dataset.scrollSettled = "false";
            }}
            onScrollEnd={() => {
              const viewport = containerRef.current?.querySelector<HTMLElement>('[role="log"]');

              if (viewport) viewport.dataset.scrollSettled = "true";

              settleAnchor();
            }}
            data={items}
            data-scroll-settled="false"
            data-placement-settled="false"
            aria-label="Replies"
            role="log"
            // Focusable from script only: Home/End hold focus here while the edge row is drawn.
            tabIndex={-1}
          >
            {renderItem}
          </VList>
        ) : (
          <div className="thread-timeline-list" />
        )}
      </SkeletonReveal>
    </div>
  );
}
