/**
 * What the UI asks for, as Effect programs. `runtime.ts` runs them for React as `actions`.
 * Failures land in the store (room errors, failed pages, failed sends), so these rarely fail.
 */
import { Clock, Effect, Fiber, Option, Predicate, Result } from "effect";
import { readBoot } from "../api/boot.ts";
import type { ApiClient } from "../api/client.ts";
import {
  me,
  messages,
  openRoomPreview,
  type PageCursor,
  joinOpenRoom as postJoin,
  markRead as postRead,
  markRoomsRead as postRoomsRead,
  presence,
  room,
  sidebar,
} from "../api/endpoints.ts";
import type { NotFound } from "../api/errors.ts";
import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { Sidebar } from "../gen/Sidebar.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";
import type { ThreadMembership } from "../gen/ThreadMembership.ts";
import {
  beginRoomRequest,
  clearRoomJoin,
  joinedAtEpoch,
  noteJoined,
  resetJoinState,
  resetRoomRereads,
} from "../store/join-state.ts";
import type { MessagePage, Timeline } from "../store/model.ts";
import type { RoomReadRollback } from "../store/reducers.ts";
import { detailWithRowFacts } from "../store/room-facts.ts";
import type { State } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { Outbox, roomSendRevision, type SendOptions } from "./outbox.ts";
import { Presence } from "./presence.ts";
import {
  changedSince,
  interruptRoomRecovery,
  invalidateRoom,
  managementEpoch,
  recoverRejectedRoomRead,
  resetRoomHandoffs,
  roomRevision,
} from "./room-refresh.ts";
import { rowTicket, withRowTicket } from "./row-ticket.ts";
import { keyedSerial } from "./serial.ts";
import { settingsEpoch } from "./settings-snapshot.ts";
import { Topics } from "./topics.ts";
import { Typing } from "./typing.ts";

/** Above this many unread messages a room opens at the first unread one, not the newest page. */
export const OPEN_AT_UNREAD_ABOVE = 40;

const roomTopic = (roomId: number) => `room:${roomId}`;

/**
 * One open of a room. `openRoom` replaces it before yielding, so a preview, a timeline page, or a
 * join that started on an older visit cannot paint over the one on screen. The focus message is
 * this visit's, never the one captured when Join was clicked.
 */
interface RoomVisit {
  readonly token: number;
  /** Identifies one mounted room view (`openRoom`..`closeRoom`); `reloadRoom` preserves it. */
  readonly mount: number;
  readonly focusMessageId: number | null;
  readonly load: number;
  readonly sendRevision: number;
  /** This visit's reads a newer room outcome (a membership fact) refused. */
  readonly refused: number;
}

let nextVisitToken = 0,
  nextMountToken = 0,
  nextLoad = 0;

const visits = new Map<number, RoomVisit>();

/** Called when a visit opens, closes or starts a newer read; see `replacementSettled`. */
const visitWatchers = new Set<() => void>();

function visitsChanged(): void {
  for (const watcher of [...visitWatchers]) watcher();
}

/**
 * Each room's latest jump to the present or message lookup hold. A visit that ends lets it go, so
 * a newer visit never waits on a window it will not land.
 */
const visitReplacements = new Map<number, number>();

/** Ends the room's jump or lookup hold, if any; a newer hold (a resync's) is left alone. */
function endVisitReplacement(roomId: number): void {
  const claim = visitReplacements.get(roomId);

  if (claim === undefined) return;

  visitReplacements.delete(roomId);
  mutations.releasePageReplacing(roomId, claim);
}

/**
 * Each room's latest jump to the present or message lookup, across all its attempts and waits. A
 * newer one supersedes it at once; a resync or the visit's first page does not.
 */
let nextExplicitReplacement = 0;

const explicitReplacements = new Map<number, number>();

/** Rooms whose `room:<id>` topic this room-view lifecycle currently holds (at most once each). */
const heldTopics = new Set<number>();

/** Serializes topic and presence transitions per room in strict FIFO order. */
let roomLifecycle = keyedSerial<number>();

function beginVisit(
  roomId: number,
  focusMessageId: number | null,
  mount = ++nextMountToken,
): RoomVisit {
  const visit: RoomVisit = {
    token: ++nextVisitToken,
    mount,
    focusMessageId,
    load: 0,
    sendRevision: roomSendRevision(roomId),
    refused: 0,
  };

  endVisitReplacement(roomId);
  explicitReplacements.delete(roomId);
  visits.set(roomId, visit);
  visitsChanged();

  return visit;
}

function sameVisit(roomId: number, token: number): boolean {
  return visits.get(roomId)?.token === token;
}

function sameMount(roomId: number, mount: number): boolean {
  return visits.get(roomId)?.mount === mount;
}

const acquireRoomTopic = (roomId: number) =>
  Effect.gen(function* () {
    if (heldTopics.has(roomId)) {
      return;
    }

    const topics = yield* Topics;

    yield* topics.acquire(roomTopic(roomId), () => {
      heldTopics.add(roomId);
    });
  });

const releaseRoomTopic = (roomId: number) =>
  Effect.gen(function* () {
    if (!heldTopics.has(roomId)) {
      return;
    }

    const topics = yield* Topics;

    yield* topics.release(roomTopic(roomId), () => {
      heldTopics.delete(roomId);
    });
  });

/** The visit on screen, or `null` when the room is closed. Recovery loops stop when it changes. */
export function roomVisitToken(roomId: number): number | null {
  return visits.get(roomId)?.token ?? null;
}

/** Test isolation. Visit tokens and join epochs outlive the store. */
export function resetRoomVisits(): void {
  visits.clear();
  visitReplacements.clear();
  explicitReplacements.clear();
  nextExplicitReplacement = 0;
  visitWatchers.clear();
  heldTopics.clear();
  roomLifecycle = keyedSerial<number>();
  resetJoinState();
  resetRoomRereads();
  resetRoomHandoffs();
  nextVisitToken = 0;
  nextMountToken = 0;
  nextLoad = 0;
}

/** Everyone the sidebar shows a presence dot for: the viewer, direct-message members and placeholders. */
export function presenceIds(data: Sidebar, viewerId?: number): readonly number[] {
  const ids = new Set<number>();

  if (viewerId !== undefined) {
    ids.add(viewerId);
  }

  for (const id of data.directPlaceholderUserIds) {
    ids.add(id);
  }

  for (const row of data.rows) {
    for (const id of row.directMemberIds) {
      ids.add(id);
    }
  }

  return [...ids];
}

/** Everyone the live sidebar shows a presence dot for, with the viewer first. */
export function storePresenceIds(state: State, viewerId?: number): readonly number[] {
  const ids = new Set<number>();
  const selfId = viewerId ?? state.me?.user.id ?? state.boot?.user.id;

  if (selfId !== undefined) {
    ids.add(selfId);
  }

  for (const id of state.sidebar.placeholderUserIds) {
    ids.add(id);
  }

  for (const row of Object.values(state.sidebar.rows)) {
    for (const id of row.directMemberIds) {
      ids.add(id);
    }
  }

  return [...ids];
}

/**
 * Boots the store: boot data, me and the sidebar (its failure is shown, not thrown). Fails only
 * when boot data or `me` can't be had. Answers the presence read for the people the sidebar
 * shows, for the caller to run beside the sync engine's connection rather than before it.
 */
export const start = Effect.fn("session.start")(function* () {
  mutations.setBoot(yield* readBoot());
  const epoch = settingsEpoch();

  mutations.setSidebarLoading();

  // Neither read needs the other: `me` and the sidebar go out together. A failed `me` fails the
  // boot and interrupts the sidebar read.
  const [account, loaded] = yield* Effect.all(
    [
      me().pipe(
        Effect.tap((account) =>
          Effect.sync(() => {
            if (settingsEpoch() === epoch) mutations.setMe(account);
          }),
        ),
      ),
      withRowTicket((since) =>
        sidebar().pipe(
          Effect.tap((data) => Effect.sync(() => mutations.loadSidebar(data, since))),
          Effect.tapError(() => Effect.sync(() => mutations.setSidebarFailed())),
          Effect.option,
        ),
      ),
    ],
    { concurrency: "unbounded" },
  );

  const ids = Option.isNone(loaded) ? [] : presenceIds(loaded.value, account.user.id);

  return readPresence(ids);
});

/** Presence for `ids`; a read that lands after a newer one (a resync's) changes nothing. */
const readPresence = Effect.fnUntraced(function* (ids: readonly number[]) {
  if (ids.length === 0) return;

  const readGen = mutations.beginPresenceRead();

  yield* presence(ids).pipe(
    Effect.tap((list) => Effect.sync(() => mutations.setPresence(list.presences, readGen))),
    Effect.catch((error) => Effect.logWarning("presence lookup failed", error.message)),
  );
});

/**
 * A first page read started beside the room's own read, at the cursor the visit was expected to
 * open at (`expectedCursor`); used only when the room's detail agrees.
 */
interface EarlyPage {
  readonly cursor: PageCursor;
  /** The hold on live arrivals taken before the read went out, which its page lands with. */
  readonly claim: number;
  readonly fiber: Fiber.Fiber<
    Effect.Success<ReturnType<typeof messages>>,
    Effect.Error<ReturnType<typeof messages>>
  >;
}

/** Expected cursors are the end (`null`) or around a message, so only those can match. */
function sameCursor(expected: PageCursor, cursor: PageCursor): boolean {
  if (expected === null || cursor === null) return expected === cursor;

  return "around" in expected && "around" in cursor && expected.around === cursor.around;
}

/**
 * Where a chat room's first page will be, when it's known before its detail arrives: around the
 * visit's focused message, or at the end when the sidebar row has too few unread messages to open
 * at the divider. `undefined` when only the detail can say (a board, a room without a row, many
 * unread).
 */
function expectedCursor(roomId: number, focusMessageId: number | null): PageCursor | undefined {
  const row = store.getState().sidebar.rows[roomId];

  if (row === undefined || row.room.kind === "board") return undefined;

  if (focusMessageId !== null) return { around: focusMessageId };

  return row.unreadCount > OPEN_AT_UNREAD_ABOVE ? undefined : null;
}

/** One attempt at the first page; `false` when a newer fresh window took its hold. */
const requestFirstPage = Effect.fnUntraced(function* (
  roomId: number,
  unread: { readonly firstUnreadMessageId: number; readonly count: number } | null,
  early: EarlyPage | null,
  current: () => boolean,
) {
  // An early page that lost its hold before the detail came was superseded by a newer fresh
  // window (a jump to the present, a message lookup, a resync). That window is the one to land.
  if (early !== null && !mutations.holdsPageReplacing(roomId, early.claim)) {
    return false;
  }

  // A read no longer current (a newer read, or a window that landed meanwhile) asks for nothing.
  if (!current() || store.getState().accountChanged) {
    return false;
  }

  const focusMessageId = visits.get(roomId)?.focusMessageId ?? null;
  const sendRevision = visits.get(roomId)?.sendRevision ?? roomSendRevision(roomId);
  let cursor: PageCursor = null;

  if (focusMessageId !== null) {
    cursor = { around: focusMessageId };
  } else if (unread !== null && unread.count > OPEN_AT_UNREAD_ABOVE) {
    cursor = { around: unread.firstUnreadMessageId };
  }

  // The early page still holds the arrivals since it went out. When the detail put the page
  // elsewhere, the page is asked for again under a hold of its own.
  const reuse = early !== null && sameCursor(early.cursor, cursor) ? early : null;

  // The hold this page lands with. A newer fresh window (a jump to the present, a message
  // lookup, a resync) takes the hold; then this page, or its failure, no longer counts.
  const claim = reuse === null ? mutations.setPageReplacing(roomId) : reuse.claim;
  const owned = () => current() && mutations.holdsPageReplacing(roomId, claim);

  const firstPage = reuse === null ? messages(roomId, cursor) : Fiber.join(reuse.fiber);

  return yield* firstPage.pipe(
    // A send from here while the page loaded lands at the present, beyond a window opened at the
    // first unread or a permalink: open at the present instead, where the reader sees it.
    Effect.flatMap((page) =>
      page.after !== null && owned() && roomSendRevision(roomId) !== sendRevision
        ? messages(roomId, null)
        : Effect.succeed(page),
    ),
    Effect.result,
    Effect.map((outcome) => {
      if (!owned()) {
        return false;
      }

      if (Result.isSuccess(outcome)) {
        mutations.applyPage(roomId, outcome.success, "replace");
      } else if (store.getState().rooms[roomId]?.detail != null) {
        // A room that left the screen meanwhile (unavailable, or a preview) keeps that outcome.
        mutations.setPageFailed(roomId);
        mutations.setRoomError(roomId, outcome.failure.message);
      }

      return true;
    }),
    // A page that will never land (superseded, or its visit closed) lets the held arrivals go.
    Effect.ensuring(Effect.sync(() => mutations.releasePageReplacing(roomId, claim))),
  );
});

/**
 * The first page: at the visit's focused message, the unread divider or the end. `landedBefore`
 * is the room's `landedPageVersion` when the read began: a fresh window that lands after it (a
 * jump to the present, a message lookup, a resync) is the reader's, and this page then never
 * replaces it. A cached window from before the read does not count.
 */
const loadFirstPage = Effect.fnUntraced(function* (
  roomId: number,
  token: number,
  unread: { readonly firstUnreadMessageId: number; readonly count: number } | null,
  load: number | null,
  landedBefore: number,
  early: EarlyPage | null,
) {
  // A newer read of this visit (a recovery) loads its own page, and a window landed since the
  // read began stays: this one's page, or its failure, no longer counts.
  const current = () =>
    sameVisit(roomId, token) &&
    (load === null || latestLoad(roomId, load)) &&
    mutations.landedPageVersion(roomId) === landedBefore;

  if (!current() || store.getState().accountChanged) {
    return;
  }

  // A fresh window already on its way that this read did not start (a jump to the present before
  // the detail came) lands first; this page is asked for only when that one fails.
  if (
    early === null &&
    store.getState().timelines[roomId]?.arrived != null &&
    !(yield* afterReplacement(roomId, current))
  ) {
    return;
  }

  // A page that lost its hold leaves the window to the fresh one that took it, and is asked
  // again only when that one ends without a window (it failed).
  let attempt = early;

  while (!(yield* requestFirstPage(roomId, unread, attempt, current))) {
    if (!(yield* afterReplacement(roomId, current))) {
      return;
    }

    attempt = null;
  }
});

/**
 * Whether a visit whose first page waited on another fresh window should ask (again): it is still
 * the visit's latest read for the same account, the room is still shown, no window has landed
 * since the read began (`current`), and no other fresh window is on its way.
 */
function needsFirstPage(roomId: number, current: () => boolean): boolean {
  const state = store.getState();

  return (
    current() &&
    !state.accountChanged &&
    state.rooms[roomId]?.detail != null &&
    state.timelines[roomId]?.arrived == null
  );
}

/** Whether nothing is left for `loadFirstPage` to wait on before deciding to ask again. */
function replacementDone(roomId: number, current: () => boolean): boolean {
  const state = store.getState();

  return (
    !current() ||
    state.accountChanged ||
    state.rooms[roomId]?.detail == null ||
    state.timelines[roomId]?.arrived == null
  );
}

/**
 * Waits for the fresh window holding the room's arrivals; answers whether the visit still needs
 * its own page.
 */
const afterReplacement = (roomId: number, current: () => boolean) =>
  replacementSettled(roomId, current).pipe(Effect.map(() => needsFirstPage(roomId, current)));

/** Waits for the fresh window holding the room's arrivals to land or end. */
const replacementSettled = (roomId: number, current: () => boolean) =>
  Effect.callback<void>((resume) => {
    if (replacementDone(roomId, current)) {
      resume(Effect.void);

      return;
    }

    const check = () => {
      if (replacementDone(roomId, current)) {
        stop();
        resume(Effect.void);
      }
    };

    const unsubscribe = store.subscribe(check);

    visitWatchers.add(check);

    function stop() {
      unsubscribe();
      visitWatchers.delete(check);
    }

    return Effect.sync(stop);
  });

/**
 * Boards keep their posts. A chat room replaces the window with this visit's first page. `load`
 * is the visit load of the read that landed `detail` (`null` for a join's), so a newer read's
 * page wins; `landedBefore` is the room's `landedPageVersion` when the read began.
 */
const loadTimeline = Effect.fnUntraced(function* (
  roomId: number,
  token: number,
  detail: RoomDetail,
  load: number | null,
  landedBefore: number,
  early: EarlyPage | null = null,
) {
  if (detail.room.kind === "board") {
    return;
  }

  yield* loadFirstPage(roomId, token, detail.unread, load, landedBefore, early);
});

/** Whether `load` is still the visit's latest room read. */
function latestLoad(roomId: number, load: number): boolean {
  return visits.get(roomId)?.load === load;
}

/** How many times a superseded join re-reads the room before it gives up and shows the load error. */
const RECOVERY_ATTEMPTS = 3;

/** Detail a join installed, and only while that join's epoch is still current. */
function currentJoinDetail(roomId: number): RoomDetail | null {
  const at = joinedAtEpoch(roomId);

  if (at === undefined || changedSince(roomId, at)) {
    return null;
  }

  return store.getState().rooms[roomId]?.detail ?? null;
}

/**
 * The read lost to a membership fact that arrived while it was in flight. A later read, with a
 * new sequence, fills what that fact did not (member counts, or the first detail). Losses while
 * that re-read is in flight share one follow-up. Confirmed mutations are not reads.
 */
let retryRejectedLoad: (
  roomId: number,
  token: number,
) => Effect.Effect<void, never, ApiClient> = () => Effect.void;

/**
 * The room's detail, then its first page. A 404 fetches the join preview; a preview 404 means the
 * room is unavailable. A preview applies only when its load is still the visit's latest. An older
 * room outcome cannot replace a newer one. Cached membership never overrides a 404, except detail
 * this session's join installed while that join's epoch is still current.
 *
 * A recovery re-read does not call `setRoomLoading`: it keeps whatever is on screen and replaces
 * it only when the fresh response still belongs to this visit. Only the visit's own initial load
 * sets `loading`.
 */
const readRoom = Effect.fnUntraced(function* (roomId: number, token: number) {
  if (!sameVisit(roomId, token)) return;

  // Noted before anything goes out, so a window that lands during this read (a jump to the
  // present before the detail came) is told apart from one cached by an earlier visit.
  const landedBefore = mutations.landedPageVersion(roomId);

  // The first page goes out beside the detail when its cursor is already known; it is left
  // (and interrupted with this read) when the detail puts the page elsewhere.
  const open = visits.get(roomId);
  const cursor = open === undefined ? undefined : expectedCursor(roomId, open.focusMessageId);

  if (cursor === undefined) {
    return yield* readRoomDetail(roomId, token, landedBefore, null);
  }

  // Live messages are held from before the page goes out, so one posted after the server read
  // the page joins it. A read that ends without landing it lets them go.
  const claim = mutations.setPageReplacing(roomId);

  yield* Effect.forkChild(messages(roomId, cursor)).pipe(
    Effect.flatMap((fiber) =>
      readRoomDetail(roomId, token, landedBefore, { cursor, claim, fiber }),
    ),
    Effect.ensuring(Effect.sync(() => mutations.releasePageReplacing(roomId, claim))),
  );
});

/**
 * Lets go of the early page's hold when the first page is asked for without it: that page would
 * otherwise wait on this read's own hold, which ends only after it. A newer hold stays.
 */
function releaseEarly(roomId: number, early: EarlyPage | null): void {
  if (early !== null) mutations.releasePageReplacing(roomId, early.claim);
}

/** `readRoom` after its early page (if any) went out. */
const readRoomDetail = Effect.fnUntraced(function* (
  roomId: number,
  token: number,
  landedBefore: number,
  early: EarlyPage | null,
) {
  const rowsSince = yield* rowTicket;

  const open = visits.get(roomId);
  const load = open?.token === token ? ++nextLoad : 0;
  const started = beginRoomRequest();

  if (open !== undefined && open.token === token) {
    visits.set(roomId, { ...open, load, sendRevision: roomSendRevision(roomId) });
    visitsChanged();
  }

  const loaded = yield* Effect.result(room(roomId));

  if (!sameVisit(roomId, token)) {
    return;
  }

  if (Result.isSuccess(loaded)) {
    const detail = withSidebarRow(loaded.success, store.getState().sidebar.rows[roomId]);

    if (mutations.setRoomDetail(detail, started)) {
      clearRoomJoin(roomId);
      yield* loadTimeline(roomId, token, detail, load, landedBefore, early);

      return;
    }

    if (!(yield* rereadRefused(roomId, token))) {
      return;
    }

    // At the cap. A removal since (the row is gone) outranks this older detail: revocations win,
    // so the room shows unavailable rather than content from before the removal.
    const row = store.getState().sidebar.rows[roomId];

    if (row === undefined) {
      if (mutations.setRoomUnavailable(roomId, beginRoomRequest(), rowsSince)) {
        mutations.setPageFailed(roomId);
      }

      return;
    }

    const capped = withSidebarRow(loaded.success, row);

    if (mutations.setRoomDetail(capped, beginRoomRequest())) {
      clearRoomJoin(roomId);
      releaseEarly(roomId, early);
      yield* loadTimeline(roomId, token, capped, load, landedBefore);
    }

    return;
  }

  // A failure from a read this visit has since read again (a recovery) changes nothing: the newer
  // read owns the screen.
  if (!latestLoad(roomId, load)) {
    return;
  }

  const kept = currentJoinDetail(roomId);

  if (kept !== null) {
    if (mutations.setRoomDetail(kept, started)) {
      releaseEarly(roomId, early);
      yield* loadTimeline(roomId, token, kept, load, landedBefore);
    }

    return;
  }

  if (Predicate.isTagged(loaded.failure, "NotFound")) {
    const preview = yield* Effect.result(openRoomPreview(roomId));
    const latest = sameVisit(roomId, token) && latestLoad(roomId, load);

    if (!latest) {
      return;
    }

    // A newer room outcome (a membership fact) outranks this preview or 404: read the room
    // again, as for a rejected detail, up to the cap; then this outcome lands.
    if (Result.isSuccess(preview)) {
      const landed =
        mutations.setRoomPreview(roomId, preview.success, started) ||
        ((yield* rereadRefused(roomId, token)) &&
          mutations.setRoomPreview(roomId, preview.success, beginRoomRequest()));

      if (landed) {
        clearRoomJoin(roomId);
        mutations.setPageFailed(roomId);
      }

      return;
    }

    if (Predicate.isTagged(preview.failure, "NotFound")) {
      const landed =
        mutations.setRoomUnavailable(roomId, started, rowsSince) ||
        ((yield* rereadRefused(roomId, token)) &&
          mutations.setRoomUnavailable(roomId, beginRoomRequest(), rowsSince));

      if (landed) {
        mutations.setPageFailed(roomId);
      }

      return;
    }

    yield* failRead(roomId, token, started, preview.failure.message);

    return;
  }

  yield* failRead(roomId, token, started, loaded.failure.message);
}, Effect.scoped);

/**
 * A room read (the visit's latest, outcome sequence `started`) failed: the error shows, and the
 * page stops waiting, only when no newer room outcome has landed. When one has (a membership
 * fact), the room is read again rather than left as it was, up to the cap.
 */
const failRead = Effect.fnUntraced(function* (
  roomId: number,
  token: number,
  started: number,
  message: string,
) {
  const landed =
    mutations.setRoomError(roomId, message, started) ||
    ((yield* rereadRefused(roomId, token)) &&
      mutations.setRoomError(roomId, message, beginRoomRequest()));

  if (landed) {
    mutations.setPageFailed(roomId);
  }
});

/** A visit reads its room at most this many times while newer membership facts refuse each read. */
const REFUSED_READS = 3;

/**
 * A newer room outcome refused this visit's read. Below the cap the room is read again (false).
 * At the cap there is no further read: answers whether the caller lands its own outcome under a
 * new sequence, which it does only while the room is still loading. Pushes that keep coming
 * still get their one follow-up each, and a read no fact overtakes lands as usual.
 */
const rereadRefused = Effect.fnUntraced(function* (roomId: number, token: number) {
  const open = visits.get(roomId);

  if (open === undefined || open.token !== token) return false;

  const refused = open.refused + 1;

  visits.set(roomId, { ...open, refused });

  if (refused < REFUSED_READS) {
    yield* retryRejectedLoad(roomId, token);

    return false;
  }

  return store.getState().rooms[roomId]?.status === "loading";
});

/** The visit's own initial load. Recovery calls `readRoom` and leaves the visible state alone. */
const loadRoom = Effect.fnUntraced(function* (roomId: number, token: number) {
  if (!sameVisit(roomId, token)) return;

  mutations.setRoomLoading(roomId);
  yield* readRoom(roomId, token);
});

retryRejectedLoad = Effect.fnUntraced(function* (roomId: number, token: number) {
  if (!sameVisit(roomId, token)) return;

  const context = yield* Effect.context<ApiClient>();
  const read = () => readRoom(roomId, token);

  // A metadata refresh's re-read may hold the slot: it then reads the room in full for this visit,
  // so the visit still reaches ready, error, unavailable or a preview.
  yield* recoverRejectedRoomRead(
    roomId,
    token,
    () => sameVisit(roomId, token),
    read,
    () => read().pipe(Effect.provideContext(context)),
  );
});

/**
 * Rooms a resync gave the viewer a membership in (`mutations.resyncSidebar`'s answer): an open
 * visit with no detail on screen (unavailable after a 404, a join preview, or a first read whose
 * outcome the resync claimed) reads its room again. One re-read per visit at a time, started only
 * for a read whose outcome a newer fact claimed, so it can't loop.
 */
export const recoverResyncedRooms = Effect.fnUntraced(function* (roomIds: readonly number[]) {
  for (const roomId of roomIds) {
    const token = roomVisitToken(roomId);

    if (token !== null && store.getState().rooms[roomId]?.detail == null) {
      yield* retryRejectedLoad(roomId, token);
    }
  }
});

/** The sidebar row's facts win over a room read that raced a rename or a membership change. */
function withSidebarRow(detail: RoomDetail, row: SidebarRow | undefined): RoomDetail {
  if (row === undefined) {
    return detail;
  }

  return detailWithRowFacts(detail, row);
}

/**
 * Lands a join the server just confirmed. The visit on screen, if any, loads around its own
 * focus. No visit records the membership and leaves the timeline to the next open.
 */
const installJoined = Effect.fnUntraced(function* (
  roomId: number,
  detail: RoomDetail,
  row: SidebarRow | null,
  started: number,
  rowsSince: number,
) {
  if (!mutations.setRoomDetail(detail, started)) {
    return;
  }

  if (row !== null) {
    const viewerId = store.getState().me?.user.id ?? store.getState().boot?.user.id ?? 0;

    mutations.landReplyRows(
      [{ seq: 0, topic: `user:${viewerId}`, type: "sidebar.row.upserted", data: row }],
      yield* Clock.currentTimeMillis,
      rowsSince,
    );
  }

  invalidateRoom(roomId);
  noteJoined(roomId, managementEpoch());

  // The preview's `present` was refused. Say it again only while this mount is still open.
  const visit = yield* roomLifecycle.run(
    roomId,
    Effect.gen(function* () {
      const visitBefore = visits.get(roomId);

      if (visitBefore === undefined) {
        return undefined;
      }

      const currentMount = () => sameMount(roomId, visitBefore.mount);
      const presenceService = yield* Presence;

      yield* presenceService.enter(roomId, currentMount);

      if (!currentMount()) {
        yield* presenceService.leave(roomId);

        return undefined;
      }

      return sameVisit(roomId, visitBefore.token) ? visitBefore : undefined;
    }),
  );

  if (visit === undefined) {
    return;
  }

  yield* loadTimeline(roomId, visit.token, detail, null, mutations.landedPageVersion(roomId));
});

/**
 * The join body is stale: the epoch moved, or the visit changed, while the POST was in flight.
 * Re-read the room. A 404 whose revision stays put is final. Anything else, including a read a
 * newer change superseded, tries again — three times, then the room's ordinary load error.
 * Try again repeats this read. The stale body is never installed.
 */
const recoverJoin = Effect.fnUntraced(function* (roomId: number) {
  let failure = "Couldn't load this room";
  let started = 0;

  for (let attempt = 0; attempt < RECOVERY_ATTEMPTS; attempt++) {
    if (attempt > 0) {
      yield* Effect.sleep(attempt === 1 ? "200 millis" : "800 millis");
    }

    const outcome = yield* rereadJoined(roomId);

    if (outcome === true) {
      return;
    }

    started = outcome.started;

    if (outcome.failure !== null) {
      failure = outcome.failure;
    }
  }

  clearRoomJoin(roomId);

  // The error lands only when no room outcome newer than the last read has.
  if (mutations.setRoomError(roomId, failure, started)) {
    mutations.setPageFailed(roomId);
  }
});

/**
 * One of `recoverJoin`'s reads: true once the room is settled (installed, or unavailable), else
 * the read's outcome sequence and its failure's message (null for a read a newer change
 * superseded).
 */
const rereadJoined = Effect.fnUntraced(function* (roomId: number) {
  const revision = invalidateRoom(roomId);
  const since = managementEpoch();
  const rowsSince = yield* rowTicket;
  const started = beginRoomRequest();
  const fetched = yield* Effect.result(room(roomId));
  const superseded = roomRevision(roomId) !== revision || changedSince(roomId, since);

  if (Result.isSuccess(fetched) && !superseded) {
    const row = store.getState().sidebar.rows[roomId];

    yield* installJoined(roomId, withSidebarRow(fetched.success, row), null, started, rowsSince);

    return true;
  }

  if (Result.isFailure(fetched) && Predicate.isTagged(fetched.failure, "NotFound") && !superseded) {
    mutations.setRoomUnavailable(roomId, started, rowsSince);

    return true;
  }

  return { failure: Result.isFailure(fetched) ? fetched.failure.message : null, started };
}, Effect.scoped);

/**
 * Joins an open room. The POST body is a hint: it lands only when the epoch and the visit are
 * still the ones the request started with. Otherwise the room is read from the server.
 */
export const joinOpenRoom = Effect.fn("session.joinOpenRoom")(function* (roomId: number) {
  const since = managementEpoch();
  const rowsSince = yield* rowTicket;
  const token = visits.get(roomId)?.token ?? null;
  const joined = yield* postJoin(roomId);
  const topics = yield* Topics;

  yield* topics.forgetRejected(roomTopic(roomId));

  if (changedSince(roomId, since) || (visits.get(roomId)?.token ?? null) !== token) {
    yield* recoverJoin(roomId);

    return;
  }

  yield* installJoined(roomId, joined.detail, joined.row, beginRoomRequest(), rowsSince);
}, Effect.scoped);

/**
 * Opens a room view: subscribes to its topic, says present, loads the detail and the first page
 * (around `focusMessageId`, else around the first unread when many are unread, else the newest).
 */
export const openRoom = Effect.fn("session.openRoom")(function* (
  roomId: number,
  focusMessageId: number | null,
) {
  let visit!: RoomVisit;
  let currentMount!: () => boolean;

  const opened = yield* roomLifecycle.run(
    roomId,
    Effect.gen(function* () {
      if (!currentMount()) {
        return false;
      }

      if (sameVisit(roomId, visit.token)) {
        yield* interruptRoomRecovery(roomId);
      }

      if (!currentMount()) {
        return false;
      }

      const presenceService = yield* Presence;

      yield* acquireRoomTopic(roomId);

      if (!currentMount()) {
        yield* releaseRoomTopic(roomId);

        return false;
      }

      yield* presenceService.enter(roomId, currentMount);

      if (!currentMount()) {
        yield* releaseRoomTopic(roomId);
        yield* presenceService.leave(roomId);

        return false;
      }

      return true;
    }),
    () => {
      visit = beginVisit(roomId, focusMessageId);
      currentMount = () => sameMount(roomId, visit.mount);
    },
  );

  if (!opened || !sameVisit(roomId, visit.token)) {
    return;
  }

  yield* loadRoom(roomId, visit.token);
});

/** Loads an open room again after an error; the subscription and presence `openRoom` took hold. */
export const reloadRoom = Effect.fn("session.reloadRoom")(function* (
  roomId: number,
  focusMessageId: number | null,
) {
  const visit = beginVisit(roomId, focusMessageId, visits.get(roomId)?.mount ?? ++nextMountToken);

  yield* interruptRoomRecovery(roomId);
  yield* loadRoom(roomId, visit.token);
});

/** Closes a room view: releases its topic, says absent, stops typing, forgets the divider. */
export const closeRoom = Effect.fn("session.closeRoom")(function* (roomId: number) {
  yield* Effect.uninterruptible(
    Effect.gen(function* () {
      const presenceService = yield* Presence;

      yield* roomLifecycle.run(
        roomId,
        Effect.gen(function* () {
          if (visits.get(roomId) === undefined) {
            yield* interruptRoomRecovery(roomId);
          }

          const typing = yield* Typing;

          yield* typing.set(roomTopic(roomId), false);
          yield* releaseRoomTopic(roomId);
          yield* presenceService.leave(roomId);
        }),
        () => {
          visits.delete(roomId);
          endVisitReplacement(roomId);
          explicitReplacements.delete(roomId);
          visitsChanged();
          presenceService.cancelNow(roomId);
          mutations.clearUnreadDivider(roomId);
        },
      );
    }),
  );
});

const loadPage = Effect.fnUntraced(function* (roomId: number, direction: "older" | "newer") {
  if (store.getState().rooms[roomId]?.detail?.room.kind === "board") return;
  const timeline = store.getState().timelines[roomId];

  if (timeline === undefined) {
    return;
  }

  const from = direction === "older" ? timeline.before : timeline.after;
  const busy = direction === "older" ? timeline.loadingOlder : timeline.loadingNewer;

  // A replacement on its way (the present, or around a message) supersedes newer pages. One that
  // landed first would go in above a send made meanwhile and push its pending row out of view.
  const replacing = direction === "newer" && timeline.arrived !== null;

  if (from === null || busy || replacing) {
    return;
  }

  // A replace bumps this id. A late page or error is dropped once it no longer matches.
  const request = mutations.setPageLoading(roomId, direction);

  yield* messages(roomId, direction === "older" ? { before: from } : { after: from }).pipe(
    Effect.tap((page) => Effect.sync(() => mutations.applyPage(roomId, page, direction, request))),
    Effect.catch(() => Effect.sync(() => mutations.setPageFailed(roomId, direction, request))),
    Effect.onInterrupt(() =>
      Effect.sync(() => mutations.setPageFailed(roomId, direction, request)),
    ),
  );
});

/**
 * One attempt at a jump or lookup: holds the room's arrivals for `page`, which lands only while
 * that hold is still current and the jump or lookup is (`current`: its visit is on screen and no
 * newer jump or lookup started). A newer jump or lookup
 * supersedes it and keeps the arrivals held for it; a visit that ended let them go. Answers `true`
 * when a resync or the visit's first page took the hold instead: their window is not the one this
 * attempt was asked for.
 */
const replaceOnce = <E, R>(
  roomId: number,
  current: () => boolean,
  page: Effect.Effect<MessagePage, E, R>,
) =>
  Effect.suspend(() => {
    const claim = mutations.setPageReplacing(roomId);
    const owned = () => current() && mutations.holdsPageReplacing(roomId, claim);

    visitReplacements.set(roomId, claim);

    return page.pipe(
      Effect.result,
      Effect.flatMap((outcome) => {
        if (!owned()) {
          // A newer jump or lookup takes this one's place in `visitReplacements`; anything else
          // that took the hold leaves it there.
          const yielded = current() && visitReplacements.get(roomId) === claim;

          return Result.isFailure(outcome) && !yielded
            ? Effect.fail(outcome.failure)
            : Effect.succeed(yielded);
        }

        if (Result.isFailure(outcome)) {
          mutations.setPageFailed(roomId);

          return Effect.fail(outcome.failure);
        }

        mutations.applyPage(roomId, outcome.success, "replace");

        return Effect.succeed(false);
      }),
      Effect.ensuring(
        Effect.sync(() => {
          if (visitReplacements.get(roomId) === claim) visitReplacements.delete(roomId);
          mutations.releasePageReplacing(roomId, claim);
        }),
      ),
    );
  });

/**
 * A jump or lookup (`replaceOnce`). When a resync or the visit's first page takes its hold, it
 * waits for that window to land or end, then asks again while the visit is still on screen and
 * `wanted` says the window still lacks what was asked for. A newer jump or lookup ends it, even
 * while it waits.
 */
const replaceWindow = <E, R>(
  roomId: number,
  page: Effect.Effect<MessagePage, E, R>,
  wanted: (timeline: Timeline) => boolean,
) =>
  Effect.suspend(() => {
    const token = roomVisitToken(roomId);
    const op = ++nextExplicitReplacement;

    const current = () =>
      roomVisitToken(roomId) === token && explicitReplacements.get(roomId) === op;

    explicitReplacements.set(roomId, op);
    // An older jump or lookup waiting on a resync stops waiting.
    visitsChanged();

    return Effect.gen(function* () {
      while (current() && (yield* replaceOnce(roomId, current, page))) {
        yield* replacementSettled(roomId, current);

        const state = store.getState();
        const timeline = state.timelines[roomId];

        if (!current() || state.accountChanged || state.rooms[roomId]?.detail == null) return;

        if (timeline?.status === "ready" && !wanted(timeline)) return;
      }
    }).pipe(
      Effect.ensuring(
        Effect.sync(() => {
          if (explicitReplacements.get(roomId) === op) explicitReplacements.delete(roomId);
        }),
      ),
    );
  });

/**
 * Loads the window around `messageId` into an open room, for views that need a message the loaded
 * window doesn't hold (the new-thread pane opened from a link). A failed load leaves the window.
 */
export const loadAround = Effect.fn("session.loadAround")(function* (
  roomId: number,
  messageId: number,
) {
  if (store.getState().rooms[roomId]?.detail?.room.kind === "board") return;

  yield* replaceWindow(
    roomId,
    messages(roomId, { around: messageId }),
    (timeline) => !timeline.ids.includes(messageId),
  ).pipe(Effect.catch((error) => Effect.logWarning("message lookup failed", error.message)));
});

/** The page before the loaded window; a no-op at the start of the room or while one loads. */
export const loadOlder = Effect.fn("session.loadOlder")(function* (roomId: number) {
  yield* loadPage(roomId, "older");
});

/** The page after the loaded window; a no-op at the present or while one loads. */
export const loadNewer = Effect.fn("session.loadNewer")(function* (roomId: number) {
  yield* loadPage(roomId, "newer");
});

/** Replaces the window with the newest page. */
export const jumpToPresent = Effect.fn("session.jumpToPresent")(function* (roomId: number) {
  if (store.getState().rooms[roomId]?.detail?.room.kind === "board") return;

  yield* replaceWindow(roomId, messages(roomId, null), (timeline) => timeline.after !== null).pipe(
    Effect.ignore,
  );
});

/** Sends a message (optimistically), to the room or one of its threads; typing stops. */
export const send = Effect.fn("session.send")(function* (
  roomId: number,
  markdown: string,
  options: SendOptions = {},
) {
  const typing = yield* Typing;
  const outbox = yield* Outbox;

  const threadId = options.threadId ?? null;

  yield* typing.set(threadId === null ? roomTopic(roomId) : `thread:${threadId}`, false);

  return yield* outbox.send(roomId, markdown, options);
});

const BULK_READ_CHUNK_SIZE = 1000;

function captureReadRollback(
  before: State,
  after: State,
  roomIds: readonly number[],
): RoomReadRollback {
  const rows = new Map<number, { readonly before: SidebarRow; readonly optimistic: SidebarRow }>();

  for (const roomId of roomIds) {
    const previous = before.sidebar.rows[roomId];
    const optimistic = after.sidebar.rows[roomId];

    if (previous !== undefined && optimistic !== undefined && previous !== optimistic) {
      rows.set(roomId, { before: previous, optimistic });
    }
  }

  const threadMemberships = new Map<
    number,
    {
      readonly roomId: number | null;
      readonly before: ThreadMembership | null;
      readonly optimistic: ThreadMembership | null;
    }
  >();

  for (const [id, optimistic] of Object.entries(after.threadMemberships)) {
    const threadId = Number(id);
    const previous = before.threadMemberships[threadId];

    if (previous !== undefined && previous !== optimistic) {
      threadMemberships.set(threadId, {
        roomId: before.threads[threadId]?.roomId ?? null,
        before: previous,
        optimistic,
      });
    }
  }

  return { rows, threadMemberships };
}

function unconfirmedRollback(
  rollback: RoomReadRollback,
  confirmed: ReadonlySet<number>,
): RoomReadRollback {
  const rows = new Map<number, { readonly before: SidebarRow; readonly optimistic: SidebarRow }>();

  for (const [roomId, entry] of rollback.rows) {
    if (!confirmed.has(roomId)) {
      rows.set(roomId, entry);
    }
  }

  const threadMemberships = new Map<
    number,
    {
      readonly roomId: number | null;
      readonly before: ThreadMembership | null;
      readonly optimistic: ThreadMembership | null;
    }
  >();

  for (const [threadId, entry] of rollback.threadMemberships) {
    if (entry.roomId === null || !confirmed.has(entry.roomId)) {
      threadMemberships.set(threadId, entry);
    }
  }

  return { rows, threadMemberships };
}

/** Marks the room read here at once, then tells the server; rolls back untouched rows on failure. */
export const markRead = Effect.fn("session.markRead")(function* (roomId: number) {
  const before = store.getState();

  mutations.markRoomRead(roomId);
  const rollback = captureReadRollback(before, store.getState(), [roomId]);

  yield* postRead(roomId).pipe(
    Effect.tapError(() => Effect.sync(() => mutations.rollbackRoomsRead(rollback))),
  );
});

/** Explicitly marks one or more rooms read (root, threads, and message inbox items). */
export const markRoomsRead = Effect.fn("session.markRoomsRead")(function* (
  roomIds: readonly number[],
) {
  const unique = [...new Set(roomIds)];

  if (unique.length === 0) {
    return;
  }

  const before = store.getState();

  mutations.markRoomsRead(unique);
  const rollback = captureReadRollback(before, store.getState(), unique);
  const confirmed = new Set<number>();

  yield* Effect.gen(function* () {
    let lastNotFound: NotFound | null = null;
    let anySucceeded = false;

    for (let offset = 0; offset < unique.length; offset += BULK_READ_CHUNK_SIZE) {
      const chunk = unique.slice(offset, offset + BULK_READ_CHUNK_SIZE);

      const reply = yield* postRoomsRead(chunk).pipe(
        Effect.map((ok) => {
          anySucceeded = true;

          return ok;
        }),
        Effect.catchTag("NotFound", (error) => {
          lastNotFound = error;

          const emptyRoomIds: readonly number[] = [];

          return Effect.succeed({ roomIds: emptyRoomIds });
        }),
      );

      for (const roomId of reply.roomIds) {
        confirmed.add(roomId);
      }
    }

    if (!anySucceeded && lastNotFound !== null) {
      return yield* Effect.fail(lastNotFound);
    }
  }).pipe(
    Effect.tapError(() =>
      Effect.sync(() => mutations.rollbackRoomsRead(unconfirmedRollback(rollback, confirmed))),
    ),
  );

  // Reconcile optimistic clears if the server skipped any inaccessible or deleted room IDs.
  if (confirmed.size < unique.length) {
    const skipped = unconfirmedRollback(rollback, confirmed);

    if (skipped.rows.size > 0 || skipped.threadMemberships.size > 0) {
      mutations.rollbackRoomsRead(skipped);
    }
  }
});
