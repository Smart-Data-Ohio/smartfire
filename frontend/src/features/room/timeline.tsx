import { useLocation, useNavigate } from "@tanstack/react-router";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { VList, type VListHandle } from "virtua";
import { toMillis } from "../../lib/time.ts";
import { prefersReducedMotion } from "../../motion/reduced-motion.ts";
import type { PendingMessage } from "../../store/model.ts";
import { emptyTimeline } from "../../store/state.ts";
import { store, useMessagesIn, useStore } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { LiveStatus } from "../../ui/live-status.tsx";
import { Skeleton, SkeletonReveal } from "../../ui/skeleton.tsx";
import { hasCards, useCardsChunkLoaded, useCardsChunkSettled } from "../cards/card-slot.tsx";
import { useEditingId } from "../messages/editing-store.ts";
import { useListEdges } from "../messages/list-edges.ts";
import { IgnoredNotice, useIgnoredReveal } from "../messages/message-content.tsx";
import { isUnreadHeld, releaseUnread } from "../messages/unread-hold.ts";
import { useChatSounds } from "../messages/use-chat-sounds.ts";
import { useToday } from "../messages/use-today.ts";
import { useViewportAnchor } from "../messages/viewport-anchor.ts";
import { DayDivider, RoomIntro, UnreadDivider } from "./dividers.tsx";
import { useFollowPosted } from "./follow-posted.ts";
import { MessageRow, PendingRow } from "./message-row.tsx";
import {
  type CommittedEdges,
  firstMessageKey,
  messageKey,
  prepended,
  type TimelineItem,
  timelineItems,
} from "./timeline-items.ts";

/** Within this many px of the end, clear unread and new-message indicators. */
const BOTTOM_SLOP = 40;

/** Start fetching the next page when this close to an edge. */
const PAGE_AHEAD = 800;

/** Classic's paginator keeps 300 messages before paging back trims away the live end. */
const LATEST_PAGE_MESSAGES = 300;

/** A message that arrived less than this ago, after the room opened, rises in. */
const LIVE_WINDOW_MS = 8000;

/**
 * Virtua measures the rows at the end before a smooth scroll starts, and drops the scroll when
 * they aren't measured within 150 ms of the last measurement (a busy main thread). Unmoved this
 * long after the list last changed size, the jump finishes at once instead.
 */
const SMOOTH_START_MS = 200;

/** Frames to wait for a permalink list to report a viewport before leaving newer paging held. */
const FOCUS_ANCHOR_ATTEMPTS = 30;

/**
 * How long a permalink may stay hidden while its window or cards are still loading.
 * Past this, placement releases, the messages show, and the unread or bottom fallback runs.
 */
const PLACEMENT_WAIT_MS = 2000;

/**
 * Placement done belongs to the focused message and the window generation it was placed in.
 * An `around` replacement bumps the generation, so that window is placed again unless the reader
 * has already taken the focus.
 */
function focusKey(focusMessageId: number | null, generation: number): string | null {
  return focusMessageId === null ? null : `${focusMessageId}:${generation}`;
}

const NO_PENDING: readonly string[] = [];

const LIST_STYLE = { display: "flex", flexDirection: "column" } as const;

function mentionsViewer(bodyHtml: string, viewerId: number | null): boolean {
  return viewerId !== null && bodyHtml.includes(`data-user-id="${viewerId}"`);
}

/** The label of the nearest day divider at or above `index`. */
function dayAt(items: readonly TimelineItem[], index: number): string | null {
  for (let cursor = Math.min(index, items.length - 1); cursor >= 0; cursor -= 1) {
    const item = items[cursor];

    if (item?.kind === "day") {
      return item.label;
    }
  }

  return null;
}

function TimelineSkeleton() {
  return (
    <div className="timeline-skeleton">
      {[68, 42, 84, 55, 30, 76].map((width, index) => (
        // The widths are distinct, so each one names its row.
        <div key={width} className="timeline-skeleton-row">
          <Skeleton width={36} height={36} radius="md" />
          <div className="timeline-skeleton-lines">
            <Skeleton width={index % 2 === 0 ? 120 : 96} height={11} />
            <Skeleton width={`${width}%`} height={11} />
          </div>
        </div>
      ))}
    </div>
  );
}

interface TimelineProps {
  readonly roomId: number;
  readonly focusMessageId: number | null;
}

/**
 * A room's timeline on virtua: only the rows near the viewport are mounted, history pages in at
 * either edge without the view jumping (`shift` keeps the anchor while older rows prepend), live
 * messages keep it pinned to the bottom, and a pill offers the way back to the present.
 */
export function Timeline({ roomId, focusMessageId }: TimelineProps) {
  const navigate = useNavigate();
  const timeline = useStore((state) => state.timelines[roomId] ?? emptyTimeline);
  const messages = useMessagesIn(timeline.ids);
  const pendingIds = useStore((state) => state.pendingByRoom[roomId] ?? NO_PENDING);
  const pendingById = useStore((state) => state.pending);
  const viewerId = useStore((state) => state.me?.user.id ?? state.boot?.user.id ?? null);
  const [openedAt] = useState(() => Date.now());
  const listRef = useRef<VListHandle | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const atBottomRef = useRef(true);
  // Placement done for this (focus, generation). Newer paging waits on the current pair, then
  // follows the present. Released on every ending: centred, a fallback, the target gone (including
  // an empty window), the retry cap, or the reader taking the focus.
  const settledKeyRef = useRef<string | null>(null);
  const [settledKey, setSettledKey] = useState<string | null>(null);
  // The focus the reader has taken. It survives a generation change and clears only when the
  // focus changes, so a late `around` replacement cannot yank them back.
  const takenFocusRef = useRef<number | null>(null);

  // Frames spent waiting for this pair's list to measure.
  const [anchorAttempt, setAnchorAttempt] = useState<{ readonly key: string; readonly n: number }>({
    key: "",
    n: 0,
  });

  // Wakes the placement effect while a window or its cards are still loading, until the deadline.
  const [, setWaitTick] = useState(0);
  const waitRef = useRef<{ key: string; at: number }>({ key: "", at: 0 });
  const claimReaderRef = useRef<() => void>(() => undefined);
  // Watches a smooth jump to the present start; reader input ends the watch.
  const jumpFrameRef = useRef(0);
  const itemCountRef = useRef(0);

  const committedRef = useRef<
    CommittedEdges & { readonly last: string | null; readonly count: number }
  >({
    first: null,
    firstMessage: null,
    last: null,
    count: 0,
  });

  // The window last placed (`room:generation:focus`).
  const [placed, setPlaced] = useState<string | null>(null);
  const [farFromPresent, setFarFromPresent] = useState(false);
  const [newBelow, setNewBelow] = useState(0);
  const [floatingDay, setFloatingDay] = useState<string | null>(null);
  const dayTimerRef = useRef<number | undefined>(undefined);

  const pending = pendingIds.flatMap((id): PendingMessage[] => {
    const entry = pendingById[id];

    return entry === undefined ? [] : [entry];
  });

  const today = useToday();

  const navigation = useLocation({
    select: (location) => location.state.__TSR_key ?? location.href,
  });

  const reveal = useIgnoredReveal(focusMessageId, navigation);
  const ignores = useStore((state) => state.ignores);

  const items = timelineItems({
    timeline,
    messages,
    pending,
    now: today,
    revealed: reveal.revealed,
    focusId: reveal.focusId,
    ignores,
  });

  // The row of the viewer's latest send from here: its key is the same pending and confirmed.
  const sentKeyRef = useRef<string | null>(null);
  const lastPending = pending.at(-1);

  if (lastPending !== undefined) {
    sentKeyRef.current = messageKey(lastPending.clientMessageId);
  }

  useEffect(() => actions.messageChimes.view(roomId), [roomId]);
  useChatSounds(roomId, () => {
    const list = listRef.current;
    const latestIds = new Set(timeline.ids.slice(-LATEST_PAGE_MESSAGES));

    const firstLatest = items.findIndex(
      (item) => item.kind === "message" && latestIds.has(item.message.id),
    );

    return (
      list !== null &&
      list.viewportSize > 0 &&
      list.findItemIndex(list.scrollOffset + list.viewportSize) >= firstLatest
    );
  });

  itemCountRef.current = items.length;

  useListEdges(containerRef, listRef, items);

  const ready = timeline.status === "ready";
  const placement = `${roomId}:${timeline.generation}:${focusMessageId ?? ""}`;
  const cardsSettled = useCardsChunkSettled();
  const cardsLoaded = useCardsChunkLoaded();

  // A loaded window that holds cards stays under the skeleton, unplaced, until their chunk
  // settles: placed earlier, the cards growing in above a permalinked row would push it out of
  // view. Only before its first placement: once placed, the list stays as it is (a card arriving
  // live or in an older page grows in place, and following and anchoring carry on).
  const awaitingCards =
    ready &&
    placed !== placement &&
    !cardsSettled &&
    items.some((item) => item.kind === "message" && hasCards(item.message));

  const firstKey = items[0]?.key ?? null;
  // The loading row disappears when a newer page lands; follow from the previous content.
  const lastKey = items.findLast((item) => item.kind !== "loading")?.key ?? null;

  // Older rows went in above the previous first row: keep the view anchored from the end.
  const shift = prepended(items, committedRef.current);
  const anchor = focusKey(focusMessageId, timeline.generation);

  const focusIndex =
    focusMessageId === null
      ? -1
      : items.findIndex((item) => item.kind === "message" && item.message.id === focusMessageId);

  const unreadIndex = items.findIndex((item) => item.kind === "unread");

  const {
    capture: captureAnchor,
    settle: settleAnchor,
    place: placeAnchor,
    isPlacing,
    canFollow,
    followEnd,
    takeControl,
    keepMounted,
  } = useViewportAnchor({
    containerRef,
    listRef,
    items,
    placement,
    placed: ready && placed === placement,
    cardsLoaded,
    shifted: shift,
    onTakeControl: () => {
      cancelAnimationFrame(jumpFrameRef.current);
      claimReaderRef.current();
    },
  });

  // A send stays mounted while it's the last row. When the present replaces the window it was
  // sent from, Virtua reads the new rows at the sizes the old ones had at those indices and
  // corrects the scroll offset as it measures them; meanwhile the end can fall outside its range
  // and the row just sent would blink out.
  const lastIndex = items.length - 1;

  const mounted =
    lastIndex >= 0 &&
    items[lastIndex]?.key === sentKeyRef.current &&
    !keepMounted.includes(lastIndex)
      ? [...keepMounted, lastIndex]
      : keepMounted;

  /** Ends placement for `key`, so newer paging is allowed to follow the present. */
  const releasePlacement = (key: string) => {
    if (settledKeyRef.current === key) {
      return;
    }

    settledKeyRef.current = key;
    setSettledKey(key);
  };

  /**
   * The reader owns this focus: a later generation may finish placing, but it must not scroll.
   * Cleared only when the focus id changes.
   */
  const claimReader = () => {
    if (focusMessageId === null) {
      return;
    }

    takenFocusRef.current = focusMessageId;

    if (anchor !== null) {
      releasePlacement(anchor);
    }
  };

  claimReaderRef.current = claimReader;

  const scrollList = (
    index: number,
    options: { align: "center" | "start" | "end" | "nearest"; offset?: number; smooth?: boolean },
  ) => {
    listRef.current?.scrollToIndex(index, options);
  };

  /** Tells the viewport anchor and the virtualiser about one programmatic place. */
  const placeRow = (
    index: number,
    options: { align: "center" | "start" | "end"; offset?: number },
  ) => {
    const viewport = containerRef.current?.querySelector<HTMLElement>("[data-message-list]");

    if (viewport != null) {
      viewport.dataset.scrollSettled = "false";
    }

    if (items[index] !== undefined) {
      placeAnchor(index, options);
    }

    scrollList(index, options);
  };

  // Place the view once per (focus, generation): on the permalinked message, on the unread
  // divider (clamped, so a short unread run just lands at the bottom), or at the bottom.
  // A new generation re-centres only when the reader has not taken this focus. Every attempt
  // either retries for a few frames or ends, which releases newer paging.
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- placement updates stop once this window is placed
  useLayoutEffect(() => {
    const list = listRef.current;
    let frame = 0;

    if (takenFocusRef.current !== null && takenFocusRef.current !== focusMessageId) {
      takenFocusRef.current = null;
    }

    const readerOwnsFocus = focusMessageId !== null && takenFocusRef.current === focusMessageId;

    const markPlaced = () => {
      if (placed !== placement) {
        setPlaced(placement);
      }
    };

    const retryOrRelease = (key: string) => {
      const tries = anchorAttempt.key === key ? anchorAttempt.n : 0;

      if (tries < FOCUS_ANCHOR_ATTEMPTS) {
        frame = requestAnimationFrame(() => {
          setAnchorAttempt((current) => {
            const n = current.key === key ? current.n : 0;

            return { key, n: n + 1 };
          });
        });

        return;
      }

      releasePlacement(key);
      markPlaced();
    };

    if (anchor !== null && settledKeyRef.current === anchor) {
      return () => cancelAnimationFrame(frame);
    }

    // The reader already left this focus. End the new window without scrolling back to it.
    if (readerOwnsFocus && anchor !== null) {
      releasePlacement(anchor);
      markPlaced();

      return () => cancelAnimationFrame(frame);
    }

    // Not loaded yet, or cards are still settling. The wait is bounded: a stalled import or a
    // window that never arrives releases, shows whatever has loaded, and uses the fallback.
    if (!ready || awaitingCards) {
      const key = anchor ?? placement;

      if (waitRef.current.key !== key) {
        waitRef.current = { key, at: performance.now() };
      }

      if (performance.now() - waitRef.current.at < PLACEMENT_WAIT_MS) {
        frame = requestAnimationFrame(() => {
          setWaitTick((tick) => tick + 1);
        });

        return () => cancelAnimationFrame(frame);
      }

      if (anchor !== null) {
        releasePlacement(anchor);
      }

      if (ready || anchor !== null) {
        markPlaced();
      }

      if (ready && list !== null && items.length > 0) {
        if (focusIndex >= 0 && list.scrollSize > 0 && list.viewportSize > 0) {
          atBottomRef.current = false;
          placeRow(focusIndex, { align: "center" });
        } else if (unreadIndex >= 0) {
          placeRow(unreadIndex, { align: "start", offset: -8 });
        } else {
          placeRow(items.length - 1, { align: "end" });
        }
      }

      return () => cancelAnimationFrame(frame);
    }

    if (anchor === null) {
      if (list !== null && items.length > 0 && placed !== placement) {
        setPlaced(placement);
        const viewport = containerRef.current?.querySelector<HTMLElement>("[data-message-list]");

        if (viewport != null) {
          viewport.dataset.scrollSettled = "false";
        }

        if (unreadIndex >= 0) {
          placeRow(unreadIndex, { align: "start", offset: -8 });
        } else {
          placeRow(items.length - 1, { align: "end" });
        }
      }

      return () => cancelAnimationFrame(frame);
    }

    // An empty window is the target already gone. Release so newer paging is not held; there
    // is no row to fall back onto.
    if (items.length === 0) {
      releasePlacement(anchor);
      markPlaced();

      return () => cancelAnimationFrame(frame);
    }

    if (list === null) {
      retryOrRelease(anchor);

      return () => cancelAnimationFrame(frame);
    }

    if (focusIndex >= 0) {
      const key = anchor;
      const measured = list.scrollSize > 0 && list.viewportSize > 0;

      // Not the bottom: a page that arrives after this must not yank back to the end.
      atBottomRef.current = false;

      if (measured) {
        placeRow(focusIndex, { align: "center" });
        releasePlacement(key);
        markPlaced();
      } else {
        const tries = anchorAttempt.key === key ? anchorAttempt.n : 0;

        if (tries < FOCUS_ANCHOR_ATTEMPTS) {
          scrollList(focusIndex, { align: "center" });
        }

        retryOrRelease(key);
      }
    } else {
      // The target is missing. Release, then the unread or bottom fallback.
      releasePlacement(anchor);
      markPlaced();

      if (unreadIndex >= 0) {
        placeRow(unreadIndex, { align: "start", offset: -8 });
      } else {
        placeRow(items.length - 1, { align: "end" });
      }
    }

    return () => cancelAnimationFrame(frame);
  });

  // Follow new rows at the bottom; count them when scrolled up.
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- only count rows appended since the previous commit
  useLayoutEffect(() => {
    const previous = committedRef.current;

    const appended =
      previous.last !== null &&
      lastKey !== previous.last &&
      !shift &&
      items.some((item) => item.key === previous.last);

    committedRef.current = {
      first: firstKey,
      firstMessage: firstMessageKey(items),
      last: lastKey,
      count: items.length,
    };

    // A reader already at the bottom still follows while a place is settling: the viewport
    // anchor's 1px check can stay open across the page that arrives after a long absence.
    if (!appended || !ready || placed !== placement || (isPlacing() && !atBottomRef.current)) {
      return;
    }

    const last = items.at(-1);
    const mine = last?.kind === "pending";

    if (canFollow() || atBottomRef.current || mine) {
      followEnd();
      scrollList(items.length - 1, { align: "end" });
    } else if (timeline.after === null) {
      setNewBelow((count) => count + Math.max(1, items.length - previous.count));
    }
  });

  useFollowPosted(`room:${roomId}`, items, listRef, followEnd);

  // A resync can leave the window short of the present with the reader at its end (more was
  // posted than a page holds while they were away): page on and offer the jump without a scroll.
  // Until this focus and generation finish placing, an unmeasured list looks like the bottom and
  // paging newer walks off the message. Once the attempt ends, this follows the present.
  useEffect(() => {
    const list = listRef.current;

    if (!ready || list === null || timeline.after === null) {
      return;
    }

    setFarFromPresent(true);

    if (anchor !== null && settledKeyRef.current !== anchor) {
      return;
    }

    loadNewerNear(list.scrollSize - list.scrollOffset - list.viewportSize);
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- when placement ends or the window's end moves, not every render
  }, [ready, timeline.after, timeline.generation, focusMessageId, settledKey]);

  // An edit opened from elsewhere (the composer's ↑) brings its row into view.
  const editingId = useEditingId();

  useEffect(() => {
    if (editingId === null) {
      return;
    }

    const index = items.findIndex(
      (item) => item.kind === "message" && item.message.id === editingId,
    );

    if (index >= 0) {
      claimReader();
      takeControl();
      scrollList(index, { align: "nearest" });
    }
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- only when a new edit starts, not on every new message
  }, [editingId]);

  useEffect(() => () => cancelAnimationFrame(jumpFrameRef.current), []);

  // "Mark unread" holds the room unread until it's left; let go when this timeline goes.
  useEffect(() => () => releaseUnread(roomId), [roomId]);

  const markReadIfDue = () => {
    const row = store.getState().sidebar.rows[roomId];

    if (
      !isUnreadHeld(roomId) &&
      // Only a landed window: an empty one still loading (whose list starts at the bottom) or one
      // a fresh page is about to replace says nothing about what the reader has seen.
      ready &&
      timeline.arrived === null &&
      atBottomRef.current &&
      timeline.after === null &&
      document.visibilityState === "visible" &&
      row !== undefined &&
      row.membership.unreadAt !== null &&
      // A window left unattended doesn't read what arrives in it; it waits for the person.
      actions.isRecentlyActive()
    ) {
      void actions.markRead(roomId).catch(() => undefined);
    }
  };

  const markReadIfDueRef = useRef(markReadIfDue);

  useEffect(() => {
    markReadIfDueRef.current = markReadIfDue;
    markReadIfDue();
  });

  // Subscribed once: each event reads the latest render's check through the ref.
  useEffect(() => {
    const onVisible = () => markReadIfDueRef.current();

    document.addEventListener("visibilitychange", onVisible);
    window.addEventListener("focus", onVisible);

    const stopWatching = actions.onActive(onVisible);

    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("focus", onVisible);
      stopWatching();
    };
  }, []);

  useEffect(() => () => window.clearTimeout(dayTimerRef.current), []);

  /** The next newer page, when the view is within `PAGE_AHEAD` of a window short of the present. */
  const loadNewerNear = (distance: number) => {
    if (distance < PAGE_AHEAD && timeline.after !== null && !timeline.loadingNewer) {
      void actions.loadNewer(roomId);
    }
  };

  const onScroll = (offset: number) => {
    const list = listRef.current;

    if (list === null) {
      return;
    }

    // Layout and virtualizer scrolls are not the reader. Ownership comes from wheel, touch,
    // scrollbar or scroller presses, navigation keys, and the jump and row-navigation calls.
    const distance = list.scrollSize - offset - list.viewportSize;

    atBottomRef.current = distance < BOTTOM_SLOP;
    captureAnchor();

    if (atBottomRef.current) {
      setNewBelow(0);
      markReadIfDue();
    }

    setFarFromPresent(timeline.after !== null || distance > list.viewportSize * 1.5);

    if (offset < PAGE_AHEAD && timeline.before !== null && !timeline.loadingOlder) {
      void actions.loadOlder(roomId);
    }

    loadNewerNear(distance);
    setFloatingDay(offset > 24 ? dayAt(items, list.findItemIndex(offset + 8)) : null);
    window.clearTimeout(dayTimerRef.current);
    dayTimerRef.current = window.setTimeout(() => setFloatingDay(null), 1200);
  };

  const jumpToPresent = () => {
    setNewBelow(0);
    claimReader();
    takeControl();

    if (focusMessageId !== null) {
      void navigate({ to: "/r/$roomId", params: { roomId }, replace: true });
    }

    if (timeline.after !== null) {
      void actions.jumpToPresent(roomId);

      return;
    }

    followEnd();
    scrollToEnd();
  };

  /**
   * Scrolls to the last row: smoothly, unless motion is reduced. A smooth scroll that hasn't
   * started `SMOOTH_START_MS` after the rows stopped measuring was dropped, and the list goes to
   * the end at once. Timed from the call alone, a slow measurement would cut short a smooth
   * scroll that Virtua had only just started.
   */
  const scrollToEnd = () => {
    const list = listRef.current;

    cancelAnimationFrame(jumpFrameRef.current);

    if (list === null) {
      return;
    }

    if (prefersReducedMotion()) {
      scrollList(items.length - 1, { align: "end" });

      return;
    }

    scrollList(items.length - 1, { align: "end", smooth: true });

    const from = list.scrollOffset;
    let size = list.scrollSize;
    let started = performance.now();

    const check = () => {
      const current = listRef.current;

      if (current === null || current.scrollOffset !== from) {
        return;
      }

      // Rows measured since: Virtua's wait starts over, and so does this one.
      if (current.scrollSize !== size) {
        size = current.scrollSize;
        started = performance.now();
      }

      if (performance.now() - started < SMOOTH_START_MS) {
        jumpFrameRef.current = requestAnimationFrame(check);

        return;
      }

      current.scrollToIndex(itemCountRef.current - 1, { align: "end" });
    };

    jumpFrameRef.current = requestAnimationFrame(check);
  };

  const renderItem = (item: TimelineItem) => {
    switch (item.kind) {
      case "intro":
        return <RoomIntro key={item.key} roomId={roomId} />;
      case "loading":
        return (
          <LiveStatus as="div" key={item.key} className="timeline-loading">
            <Spinner label="Loading messages" />
          </LiveStatus>
        );
      case "day":
        return <DayDivider key={item.key} label={item.label} />;
      case "unread":
        return <UnreadDivider key={item.key} count={item.count} />;
      case "earlier":
        // Room timelines page older messages on scroll; only a board post's thread has this row.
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
      case "pending":
        return <PendingRow key={item.key} pending={item.pending} groupStart={item.groupStart} />;
      case "message": {
        const created = toMillis(item.message.createdAt);

        return (
          <MessageRow
            key={item.key}
            message={item.message}
            groupStart={item.groupStart}
            mentionsMe={mentionsViewer(item.message.bodyHtml, viewerId)}
            focused={item.message.id === focusMessageId}
            live={created > openedAt && Date.now() - created < LIVE_WINDOW_MS}
            onNavigate={(allowEnd) => {
              claimReader();
              takeControl(allowEnd);
            }}
          />
        );
      }
    }
  };

  return (
    <div className="timeline" ref={containerRef}>
      <SkeletonReveal loading={!ready || awaitingCards} skeleton={<TimelineSkeleton />}>
        {ready ? (
          <VList
            ref={listRef}
            className="timeline-list"
            // A column, so the content can sit at the bottom of a short room (CSS margin-top: auto).
            style={LIST_STYLE}
            shift={shift}
            bufferSize={600}
            keepMounted={mounted}
            onScroll={onScroll}
            onScrollCapture={(event) => {
              if (event.target === event.currentTarget)
                event.currentTarget.dataset.scrollSettled = "false";
            }}
            onScrollEnd={() => {
              const viewport =
                containerRef.current?.querySelector<HTMLElement>("[data-message-list]");

              if (viewport) viewport.dataset.scrollSettled = "true";

              settleAnchor();
            }}
            data={items}
            aria-label="Messages"
            role="log"
            // Focusable from script only: Home/End hold focus here while the edge row is drawn.
            tabIndex={-1}
            data-message-list
            data-scroll-settled="false"
            data-placement-settled="false"
          >
            {renderItem}
          </VList>
        ) : (
          <div className="timeline-list" />
        )}
      </SkeletonReveal>
      <div className="timeline-day-float" data-open={floatingDay !== null} aria-hidden="true">
        {floatingDay}
      </div>
      <div className="timeline-jump" data-open={ready && (farFromPresent || newBelow > 0)}>
        <Button
          variant="secondary"
          size="sm"
          icon="arrow-down"
          onClick={jumpToPresent}
          tabIndex={farFromPresent || newBelow > 0 ? 0 : -1}
        >
          {newBelow > 0
            ? `${newBelow} new ${newBelow === 1 ? "message" : "messages"}`
            : "Jump to present"}
        </Button>
      </div>
    </div>
  );
}
