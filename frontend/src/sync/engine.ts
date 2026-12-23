import {
  Clock,
  Context,
  Deferred,
  Effect,
  Layer,
  Predicate,
  Queue,
  Ref,
  Result,
  Schedule,
  type Scope,
  Stream,
} from "effect";
import { board } from "../api/board-endpoints.ts";
import type { ApiClient } from "../api/client.ts";
import {
  boot,
  presence as fetchPresence,
  messages,
  openRoomPreview,
  room,
  sidebar,
  users,
} from "../api/endpoints.ts";
import { blocks } from "../api/people-endpoints.ts";
import { threadMessages } from "../api/thread-endpoints.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import { browserDeviceClass } from "../lib/device-class.ts";
import { ignoresStale } from "../store/ignores.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import type { ConnectionStatus, Timeline } from "../store/model.ts";
import { nextExpiry } from "../store/reducers.ts";
import { detailWithRowFacts } from "../store/room-facts.ts";
import { searchMutations } from "../store/search.ts";
import type { SidebarState, State } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { captureWorkRead, workDetailStale } from "../store/work.ts";
import { ACTIVITY_REQUEST_TIMEOUT, loadUnreadCount } from "./activity-actions.ts";
import { Cursor } from "./cursor.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink, type SyncSender } from "./link.ts";
import { Presence } from "./presence.ts";
import type { ServerFrame } from "./protocol.ts";
import {
  invalidateRoom,
  markRoomsChanged,
  markSidebarSnapshot,
  recoverRejectedRoomRead,
  roomRefreshIds,
  roomRevision,
} from "./room-refresh.ts";
import { rowTicket, withRowTicket } from "./row-ticket.ts";
import { recoverResyncedRooms, roomVisitToken, storePresenceIds } from "./session.ts";
import { applySettingsSnapshot, beginSettingsEpoch } from "./settings-snapshot.ts";
import { paneProblem, refetchThread, UNAVAILABLE } from "./settle.ts";
import { answeredForThisPage, reloadForNewSignIn, stopRunForNewSignIn } from "./sign-in-change.ts";
import { emitResync, emitSyncEvents } from "./signals.ts";
import { SyncSocket, SyncSocketError } from "./socket.ts";
import { threadAccessChanges } from "./thread-access-sync.ts";
import { threadTopic } from "./thread-actions.ts";
import {
  beginThreadLoad,
  finishThreadLoad,
  isGoneFocus,
  isLatestThreadLoad,
  loadThreadHeader,
  openAtNewest,
  pendingThreadFocus,
} from "./thread-loads.ts";
import { reconcileMembership, unreadsToReconcile } from "./thread-membership-sync.ts";
import { Topics } from "./topics.ts";
import { refresh as refreshWork } from "./work-actions.ts";

/**
 * A loaded window that stops short of the present: a permalink, a jump back, or a window the
 * newest page no longer meets. A resync's newest page would replace it and yank the reader away,
 * so the page around its middle is re-read in place instead (dropping what was deleted meanwhile);
 * the pages towards the present load fresh as they scroll down. (Checked when the newest page
 * lands, so a permalink that loads while the refetch is in flight wins.)
 */
function readingHistory(timeline: Timeline | undefined): boolean {
  return timeline !== undefined && timeline.status === "ready" && timeline.after !== null;
}

/** The message in the middle of a window away from the present, to re-read the page around. */
function middleOf(timeline: Timeline | undefined): number | null {
  if (timeline === undefined || !readingHistory(timeline)) {
    return null;
  }

  return timeline.ids[Math.floor(timeline.ids.length / 2)] ?? null;
}

/** The server pings after 15 s idle; this long without any frame means the socket is dead. */
export const SILENCE_LIMIT_MS = 30_000;

/** Retries of a failed ignore snapshot before it waits for the next resume or event. */
const BLOCKS_RETRIES = 3;

const blocksRetrySchedule = Schedule.exponential("500 millis", 2).pipe(Schedule.jittered);

/** How long the user resync's boot and sidebar reads may take before they count as failed. */
const RESYNC_READ_TIMEOUT = "15 seconds";

/** How long one ignore snapshot request may take before it counts as failed. */
const BLOCKS_REQUEST_TIMEOUT = "10 seconds";

/** A connection that lasted this long resets the reconnect backoff. */
export const STABLE_AFTER_MS = 60_000;

/** Reconnect delays: exponential from 250 ms, factor 2, jittered, capped at 30 s. */
export const reconnectSchedule = Schedule.min([
  Schedule.exponential("250 millis", 2).pipe(Schedule.jittered),
  Schedule.spaced("30 seconds"),
]);

/**
 * Events covered by fresh sidebar and activity snapshots. After a reload, replay starts at the
 * stored cursor, so replaying covered events would change the freshly loaded state.
 */
const SNAPSHOT_EVENTS: ReadonlySet<SyncEvent["type"]> = new Set([
  "room.unread",
  "room.read",
  "sidebar.row.upserted",
  "sidebar.row.removed",
  "workspace.layout.updated",
  "activity.item",
  "activity.removed",
  "activity.read",
]);

/** Frames this close together land in one store commit. */
const COALESCE_WINDOW = "16 millis";

const COALESCE_MAX = 256;

const setConnection = (status: ConnectionStatus) =>
  Effect.sync(() => mutations.setConnection(status));

/** `12` for `room:12`, else `null`. */
function roomIdOf(topic: string): number | null {
  const match = /^room:(\d+)$/.exec(topic);

  return match === null ? null : Number(match[1]);
}

/** `88` for `thread:88`, else `null`. */
function threadIdOf(topic: string): number | null {
  const match = /^thread:(\d+)$/.exec(topic);

  return match === null ? null : Number(match[1]);
}

/**
 * The loaded sidebar gained a room (joined, added, or access regained). The server sends no
 * `activity.item` for what the viewer can see again there, so the inbox has to be read afresh.
 */
export function roomsAdded(previous: SidebarState, next: SidebarState): boolean {
  if (previous.status !== "ready" || next.rows === previous.rows) {
    return false;
  }

  return Object.keys(next.rows).some((roomId) => !Object.hasOwn(previous.rows, roomId));
}

/** Authors of new messages the store has no user record for. */
function unknownAuthors(events: readonly SyncEvent[]): readonly number[] {
  const known = store.getState().users;
  const missing = new Set<number>();

  for (const event of events) {
    if (
      (event.type === "message.created" || event.type === "thread.created") &&
      known[event.data.creatorId] === undefined
    ) {
      missing.add(event.data.creatorId);
    }

    if (event.type === "activity.item" && event.data.item !== null) {
      const creatorId = event.data.item.source.creatorId;

      if (creatorId !== null && known[creatorId] === undefined) {
        missing.add(creatorId);
      }
    }

    if (event.type === "sidebar.row.upserted") {
      // An agent can write in a DM it isn't a member of.
      const author = event.data.lastMessage?.creatorId;

      for (const userId of [
        ...event.data.directMemberIds,
        ...(author === undefined ? [] : [author]),
      ]) {
        if (known[userId] === undefined) {
          missing.add(userId);
        }
      }
    }
  }

  return [...missing];
}

function landRefreshedRoom(
  detail: RoomDetail,
  revision: number,
  started: number,
): "applied" | "skipped" | "rejected" {
  const state = store.getState();
  const roomId = detail.room.id;
  const view = state.rooms[roomId];

  if (roomRevision(roomId) !== revision || view == null) {
    return "skipped";
  }

  // Unavailable, or a join preview, has no detail this refresh may replace. A first load does.
  if (view.detail == null && view.status !== "loading") {
    return "skipped";
  }

  // A read/unread or placement row may have landed while this request was pending.
  const row = state.sidebar.rows[roomId];

  const landed = mutations.setRoomDetail(
    row === undefined ? detail : detailWithRowFacts(detail, row),
    started,
  );

  return landed ? "applied" : "rejected";
}

/**
 * The sync engine's main fiber: connect, `hello` (resume point and topics), then apply what the
 * server sends, reconnecting with backoff whenever the socket drops, goes silent, or the server
 * says `bye{reconnect:true}`. Also drops each typing entry and tombstone the moment it lapses
 * and runs the presence heartbeat. Everything reads time from Effect's `Clock`.
 */
export class Engine extends Context.Service<
  Engine,
  {
    /** Runs until `bye{reconnect:false}` or interruption. */
    readonly run: Effect.Effect<void>;
  }
>()("smartfire/sync/Engine") {
  static readonly layer = Layer.effect(
    Engine,
    Effect.gen(function* () {
      const socket = yield* SyncSocket;
      const link = yield* SyncLink;
      const cursor = yield* Cursor;
      const topics = yield* Topics;
      const presence = yield* Presence;
      const lifecycle = yield* Lifecycle;
      const api = yield* Effect.context<ApiClient>();
      /** Asks for the ignore snapshot; asks made while one is pending are one ask. */
      const blocksWanted = yield* Queue.sliding<void>(1);
      /** Abandons the ignore snapshot request in flight. */
      const blocksRestart = yield* Queue.sliding<void>(1);
      /** The user resync's boot or sidebar read failed or stalled: the next resume reads again. */
      const userResyncStale = yield* Ref.make(false);
      /** The server answered for someone else: the run stops, then the page reloads. */
      const signedOut = yield* Deferred.make<void>();

      /** Whether `userId`, as the server just answered for, isn't who this page signed in as. */
      const signedInElsewhere = (userId: number) => {
        const me = store.getState().me;

        return me !== null && me.user.id !== userId;
      };

      /**
       * Stops the page for good (no more requests or store changes), then the run; `run` reloads
       * the page once everything in it has ended.
       */
      const leaveForNewSignIn = Effect.andThen(
        Effect.sync(() => mutations.markAccountChanged()),
        Effect.asVoid(Deferred.succeed(signedOut, undefined)),
      );

      /** The cursor came from storage (a reload) and no `welcome` has been handled yet. */
      const restored = yield* Ref.make((yield* cursor.get) !== null);
      /** Snapshot events through this sequence are covered by the initial refetch. */
      const snapshotThrough = yield* Ref.make(Number.NEGATIVE_INFINITY);
      /** Replayed messages update the store, but must not play sounds. */
      const replayThrough = yield* Ref.make(Number.NEGATIVE_INFINITY);
      /** Counts connections, so a sidebar read that outlives its connection can't vouch for the next. */
      const connections = yield* Ref.make(0);
      /** A resume's replay is still on its way: the sidebar catches up once it has been applied. */
      const replayOwed = yield* Ref.make(false);
      /** The connection whose user resync failed to read the sidebar: it reads again until one lands. */
      const sidebarReadFailed = yield* Ref.make<number | null>(null);
      /** Wakes the connection's `retrySidebarRead`. */
      const sidebarRetryWanted = yield* Queue.sliding<void>(1);
      /** Numbers the user resync's sidebar reads: only the newest may install or settle the gate. */
      const sidebarReads = yield* Ref.make(0);

      const activitySnapshotThrough = yield* Ref.make({
        generation: store.getState().activity.generation,
        through: Number.NEGATIVE_INFINITY,
      });

      /**
       * A refresh lost to a membership fact. A later read, at the room's current revision and a
       * new sequence, replaces it. Losses while that re-read is in flight share one follow-up.
       * The fact itself is not read again.
       */
      let retryRejectedRefresh: (roomId: number) => Effect.Effect<void> = () => Effect.void;

      /** Refetch room metadata at its current management revision, including lost access. */
      const resyncRoomDetail = Effect.fnUntraced(function* (roomId: number, revision: number) {
        const rowsSince = yield* rowTicket;
        const started = beginRoomRequest();
        const detail = yield* Effect.result(room(roomId));

        if (Result.isSuccess(detail) && roomRevision(roomId) === revision) {
          markRoomsChanged([roomId]);

          if (landRefreshedRoom(detail.success, revision, started) === "rejected") {
            yield* retryRejectedRefresh(roomId);
          }
        } else if (
          Result.isFailure(detail) &&
          roomRevision(roomId) === revision &&
          Predicate.isTagged(detail.failure, "NotFound")
        ) {
          // A previewed room is not a membership: this 404 is expected. Reload the preview
          // instead of treating the reconnect as lost access.
          let unavailableAt = started;

          if (store.getState().rooms[roomId]?.preview != null) {
            unavailableAt = beginRoomRequest();
            const preview = yield* Effect.result(openRoomPreview(roomId));

            if (roomRevision(roomId) !== revision) {
              return "preview";
            }

            if (Result.isSuccess(preview)) {
              // A join can install the membership while this refetch is in flight.
              if (store.getState().rooms[roomId]?.detail == null) {
                mutations.setRoomPreview(roomId, preview.success, unavailableAt);
              }

              return "preview";
            }

            if (!Predicate.isTagged(preview.failure, "NotFound")) {
              return "preview";
            }
          }

          markRoomsChanged([roomId]);
          mutations.setRoomUnavailable(roomId, unavailableAt, rowsSince);

          return false;
        }

        return true;
      }, Effect.scoped);

      /**
       * The room's detail and newest page, merged in while `claim` still holds the room's
       * arrivals; `false` when the room is not shown, or a newer fresh window (a jump to the
       * present, a message lookup) took the hold and lands instead.
       */
      const resyncNewest = Effect.fnUntraced(function* (
        roomId: number,
        revision: number,
        claim: number,
      ) {
        const [available, newest] = yield* Effect.all(
          [resyncRoomDetail(roomId, revision), Effect.result(messages(roomId, null))],
          { concurrency: 2 },
        );

        const owned = mutations.holdsPageReplacing(roomId, claim);

        if (available !== true) {
          if (available === false && owned) {
            mutations.setPageFailed(roomId);
          }

          return false;
        }

        if (!owned) {
          return false;
        }

        if (Result.isFailure(newest)) {
          return yield* Effect.fail(newest.failure);
        }

        mutations.applyPage(roomId, newest.success, "resync");

        return true;
      });

      /**
       * A room's newest page, merged into the window the reader is on (`resync`); then, for a
       * window away from the present, the page around its middle re-read in place.
       */
      const resyncRoom = Effect.fnUntraced(function* (roomId: number) {
        const state = store.getState();
        const held = state.boards[roomId];
        const revision = roomRevision(roomId);

        const kind =
          state.rooms[roomId]?.detail?.room.kind ?? state.sidebar.rows[roomId]?.room.kind;

        if (kind === "board") {
          // A missed `board.automations.changed` can't be replayed either.
          mutations.boardAutomationsChanged(roomId);

          if (held !== undefined) mutations.setBoardLoading(roomId, held.query);
          const generation = store.getState().boards[roomId]?.generation;

          const read = captureWorkRead(store.getState());

          const [available, listing] = yield* Effect.all(
            [
              resyncRoomDetail(roomId, revision),
              held === undefined
                ? Effect.succeed(null)
                : Effect.result(board(roomId, { ...held.query, page: held.page })),
            ],
            { concurrency: 2 },
          );

          if (available !== true) {
            if (available === false && generation !== undefined) {
              mutations.setBoardError(roomId, generation, "This room is no longer available.");
            }

            return;
          }

          if (listing !== null && generation !== undefined) {
            if (Result.isSuccess(listing)) {
              mutations.loadBoardListing(listing.success, generation, read);
            } else {
              mutations.setBoardError(roomId, generation, listing.failure.message);
              yield* Effect.logWarning("sync: board resync failed", listing.failure.message);
            }
          }

          return;
        }

        // Ended however the newest page does not land (unavailable, failed, interrupted), so
        // live messages are never held for a window that will not come.
        const claim = mutations.setPageReplacing(roomId);

        const landed = yield* resyncNewest(roomId, revision, claim).pipe(
          // A failure ends only this resync's own window: a newer one keeps what it holds.
          Effect.tapError(() =>
            Effect.sync(() => {
              if (mutations.holdsPageReplacing(roomId, claim)) mutations.setPageFailed(roomId);
            }),
          ),
          Effect.ensuring(Effect.sync(() => mutations.releasePageReplacing(roomId, claim))),
        );

        if (!landed) {
          return;
        }

        const resynced = mutations.landedPageVersion(roomId);
        const anchor = middleOf(store.getState().timelines[roomId]);

        if (anchor === null) {
          return;
        }

        const page = yield* messages(roomId, { around: anchor });
        const timeline = store.getState().timelines[roomId];

        // A fresh window that landed, or is on its way, since (a jump to the present) is the
        // reader's: the re-read neither replaces it nor takes the arrivals held for it.
        if (
          mutations.landedPageVersion(roomId) === resynced &&
          timeline?.arrived == null &&
          readingHistory(timeline)
        ) {
          mutations.applyPage(roomId, page, "refresh");
        }
      });

      /** As `resyncRoom` for a thread's replies, plus its header: status, permissions, membership. */
      const resyncThread = Effect.fnUntraced(function* (threadId: number, ticket?: number) {
        // A permalink's load this supersedes still wants its reply: open around it instead.
        const focus = pendingThreadFocus(threadId);
        const load = ticket ?? beginThreadLoad(threadId, focus);

        mutations.setThreadPageReplacing(threadId);

        const [detail, newest] = yield* Effect.all(
          [
            loadThreadHeader(threadId, load),
            Effect.result(threadMessages(threadId, focus === null ? null : { around: focus })),
          ],
          { concurrency: 2 },
        );

        // A newer load (the pane's Try again, or another resync) decides what the pane shows.
        if (!isLatestThreadLoad(threadId, load)) {
          return;
        }

        const problem = paneProblem(detail);
        const pane = store.getState().threadPanes[threadId];

        // A pane already showing the thread keeps it through a failed refresh; one still loading
        // (whose own load this superseded) or failed says why, with Try again.
        if (
          problem !== null &&
          pane !== undefined &&
          (problem === UNAVAILABLE || pane.status !== "ready")
        ) {
          mutations.setThreadPaneError(threadId, problem);
        }

        if (Result.isFailure(newest)) {
          // The permalink's reply may be gone while the thread is still there (see `openAtNewest`).
          if (focus !== null && problem === null && isGoneFocus(newest.failure)) {
            return yield* openAtNewest(threadId, load);
          }

          return yield* Effect.fail(newest.failure);
        }

        // Only once its page is in does a permalink's focus stop carrying over (see `loadPane`).
        if (focus !== null) {
          mutations.applyThreadPage(threadId, newest.success, "replace");
          finishThreadLoad(threadId, load);

          return;
        }

        mutations.applyThreadPage(threadId, newest.success, "resync");

        const anchor = middleOf(store.getState().threadTimelines[threadId]);

        if (anchor === null) {
          return;
        }

        const page = yield* threadMessages(threadId, { around: anchor });

        if (
          isLatestThreadLoad(threadId, load) &&
          readingHistory(store.getState().threadTimelines[threadId])
        ) {
          mutations.applyThreadPage(threadId, page, "refresh");
        }
      });

      /** The badge from the server; a failure keeps the count shown. */
      const refreshUnreadCount = (through?: number) => {
        const generation = store.getState().activity.generation;

        return loadUnreadCount(generation).pipe(
          Effect.timeout(ACTIVITY_REQUEST_TIMEOUT),
          Effect.tap(() =>
            through === undefined
              ? Effect.void
              : Ref.update(activitySnapshotThrough, (held) =>
                  held.generation === generation &&
                  store.getState().activity.generation === generation
                    ? { generation, through: Math.max(held.through, through) }
                    : held,
                ),
          ),
          Effect.catch((error) =>
            Effect.logWarning("sync: activity count refresh failed", error.message),
          ),
          Effect.provideContext(api),
        );
      };

      /**
       * Refreshes workspace presence for the viewer and visible sidebar people once `/api/v1/sync`
       * has established its presence lease. Capturing `presenceClock` before the request lets any
       * newer live presence event win over an older HTTP snapshot.
       */
      const refreshPresence = (viewerId: number | null) =>
        Effect.suspend(() => {
          const state = store.getState();
          const ids = storePresenceIds(state, viewerId ?? undefined);

          if (ids.length === 0) {
            return Effect.void;
          }

          const readGen = mutations.beginPresenceRead();

          return fetchPresence(ids).pipe(
            Effect.timeout(RESYNC_READ_TIMEOUT),
            Effect.tap((list) => Effect.sync(() => mutations.setPresence(list.presences, readGen))),
            Effect.catch((error) =>
              Effect.logWarning("sync: presence refresh failed", error.message),
            ),
            Effect.provideContext(api),
          );
        });

      /** Asks `followBlocks` for the ignore snapshot: a change may have been missed. */
      const requestBlocks = Effect.sync(() => {
        mutations.invalidateIgnores();
        Queue.offerUnsafe(blocksWanted, undefined);
      });

      /**
       * Abandons the snapshot request in flight, if any (a reconnect that can't replay, or a new
       * person signed in): the ask that follows starts a fresh one.
       */
      const restartBlocks = Effect.sync(() => {
        Queue.offerUnsafe(blocksRestart, undefined);
      });

      /**
       * One snapshot request; it covers what was invalidated before it started. The server says
       * whose list it is: someone else's means another sign-in, and the page reloads.
       */
      const fetchBlocks = Effect.suspend(() => {
        const coveredAt = store.getState().ignores.invalidatedAt;

        return blocks().pipe(
          Effect.timeout(BLOCKS_REQUEST_TIMEOUT),
          Effect.flatMap((snapshot) =>
            Effect.sync(() => {
              if (answeredForThisPage(snapshot.viewerId)) {
                mutations.setBlocks(snapshot, coveredAt);
              }
            }),
          ),
        );
      });

      /**
       * Fetches the ignore snapshot one request at a time, for the engine's whole run. Asks that
       * land meanwhile share one follow-up, made only if the set is still stale once the current
       * one lands. A fetch that fails or times out on every try leaves the set stale and drops the
       * asks behind it: the next resume or event asks again. `restartBlocks` abandons it early.
       */
      const followBlocks = Effect.gen(function* () {
        while (true) {
          yield* Queue.take(blocksWanted);

          if (!ignoresStale(store.getState().ignores)) continue;

          // A restart asked for before this run began is already served by it.
          yield* Queue.clear(blocksRestart);

          const fetched = yield* Effect.raceFirst(
            fetchBlocks.pipe(
              Effect.retry({ schedule: blocksRetrySchedule, times: BLOCKS_RETRIES }),
              Effect.provideContext(api),
              Effect.result,
            ),
            Effect.as(Queue.take(blocksRestart), null),
          );

          if (fetched !== null && Result.isFailure(fetched)) {
            yield* Effect.logWarning("sync: ignore snapshot failed", fetched.failure.message);
            mutations.invalidateIgnores();
            yield* Queue.clear(blocksWanted);
          }
        }
      });

      /** REST refetch for topics the server can't replay: the sidebar, a room or a thread. */
      const resync = Effect.fnUntraced(function* (
        scope: Scope.Scope,
        topicList: readonly string[],
        activityThrough?: number,
        sidebarThrough?: number,
      ) {
        // What the store doesn't hold (an open calendar's events) reads itself again meanwhile.
        emitResync(topicList);

        for (const topic of topicList) {
          const roomId = roomIdOf(topic);
          const threadId = threadIdOf(topic);

          if (topic === "user") {
            // The sidebar may be behind the server until this read lands.
            const connection = yield* Ref.get(connections);
            const read = yield* Ref.updateAndGet(sidebarReads, (count) => count + 1);
            const newest = Effect.map(Ref.get(sidebarReads), (latest) => latest === read);

            yield* Ref.set(replayOwed, false);
            mutations.setSidebarCaughtUp(false);

            // `followBlocks` fetches the ignore snapshot apart from these reads: one that stalls
            // or fails doesn't hold it up.
            yield* requestBlocks;

            // Who is signed in, before their sidebar can render over this page: someone else
            // (another tab switched accounts) means a reload.
            const signedIn = yield* boot().pipe(
              Effect.timeout(RESYNC_READ_TIMEOUT),
              Effect.tap((data) =>
                Effect.sync(() => mutations.setWorkspaceStyles(data.customStyles)),
              ),
              Effect.map((data) => data.user.id),
              Effect.catch((error) =>
                Effect.logWarning("sync: workspace styles resync failed", error.message).pipe(
                  Effect.as(null),
                ),
              ),
              Effect.provideContext(api),
            );

            if (signedIn !== null && signedInElsewhere(signedIn)) {
              yield* leaveForNewSignIn;

              return;
            }

            const installed = yield* withRowTicket((since) =>
              sidebar().pipe(
                Effect.timeout(RESYNC_READ_TIMEOUT),
                Effect.flatMap((data) =>
                  Effect.gen(function* () {
                    // A newer read started meanwhile: its snapshot, not this older one, stands.
                    if (!(yield* newest)) return false;

                    // Authoritative: every HTTP reply already on its way is stale now.
                    const restored = mutations.resyncSidebar(data, since);

                    // The snapshot is newer than any room write still on its way.
                    markSidebarSnapshot();

                    // A room it gave back that shows as unavailable reads itself again.
                    yield* Effect.forkIn(recoverResyncedRooms(restored), scope);

                    return true;
                  }),
                ),
              ),
            ).pipe(
              Effect.catch((error) =>
                Effect.logWarning("sync: sidebar resync failed", error.message).pipe(
                  Effect.as(false),
                ),
              ),
              Effect.provideContext(api),
            );

            if (!(yield* newest)) {
              // A newer read started meanwhile: it alone settles the snapshot and the gate.
              yield* Effect.logDebug("sync: superseded sidebar read dropped");
            } else {
              // Replayed layout events are covered only by a snapshot that actually installed.
              if (installed && sidebarThrough !== undefined) {
                yield* Ref.set(snapshotThrough, sidebarThrough);
              }

              // A read that failed or stalled is made again on the next resume.
              yield* Ref.set(userResyncStale, signedIn === null || !installed);

              if ((yield* Ref.get(connections)) === connection) {
                if (installed) {
                  yield* Ref.set(sidebarReadFailed, null);
                  mutations.setSidebarCaughtUp(true);
                } else {
                  yield* Ref.set(sidebarReadFailed, connection);
                  Queue.offerUnsafe(sidebarRetryWanted, undefined);
                }
              }
            }

            // The inbox, saved and scheduled lists can't be replayed either: they reload when
            // next shown, and the badge and presence refresh now.
            mutations.markInboxStale();
            yield* Effect.forkChild(refreshUnreadCount(activityThrough));
            yield* Effect.forkIn(refreshPresence(signedIn), scope);
          } else if (roomId !== null) {
            // `resyncRoom` ends its own window on failure; a newer one is left alone.
            yield* resyncRoom(roomId).pipe(
              Effect.catch((error) =>
                Effect.logWarning(`sync: ${topic} resync failed`, error.message),
              ),
              Effect.provideContext(api),
            );
          } else if (threadId !== null) {
            yield* resyncThread(threadId).pipe(
              Effect.catch((error) =>
                Effect.sync(() => mutations.setThreadPageFailed(threadId)).pipe(
                  Effect.andThen(Effect.logWarning(`sync: ${topic} resync failed`, error.message)),
                ),
              ),
              Effect.provideContext(api),
            );
          }
        }
      });

      const fetchUsers = (ids: readonly number[]) =>
        users(ids).pipe(
          Effect.tap((list) => Effect.sync(() => mutations.mergeUsers(list.users))),
          Effect.catch((error) => Effect.logWarning("sync: author lookup failed", error.message)),
          Effect.provideContext(api),
        );

      const refreshRoom = (roomId: number, revision: number, allow: () => boolean = () => true) =>
        withRowTicket((rowsSince) => {
          if (!allow()) return Effect.void;

          const started = beginRoomRequest();

          return room(roomId).pipe(
            Effect.tap((detail) =>
              Effect.gen(function* () {
                if (!allow()) return;

                if (landRefreshedRoom(detail, revision, started) === "rejected") {
                  yield* retryRejectedRefresh(roomId);
                }
              }),
            ),
            Effect.catch((error) => {
              if (!allow()) return Effect.void;

              return Effect.sync(() => {
                if (roomRevision(roomId) === revision && Predicate.isTagged(error, "NotFound")) {
                  mutations.setRoomUnavailable(roomId, started, rowsSince);
                }
              }).pipe(
                Effect.andThen(
                  Effect.logWarning("sync: room metadata refresh failed", error.message),
                ),
              );
            }),
          );
        }).pipe(Effect.provideContext(api));

      retryRejectedRefresh = Effect.fnUntraced(function* (roomId: number) {
        const visit = roomVisitToken(roomId);
        const owns = () => roomVisitToken(roomId) === visit;

        yield* recoverRejectedRoomRead(roomId, visit, owns, () =>
          refreshRoom(roomId, roomRevision(roomId), owns),
        );
      });

      const threadRecoveries = new Map<number, number>();

      /**
       * After a batch changed the viewer's access to private threads: a lost thread leaves the
       * cached search results, and the inbox (which no longer lists it, or lists it again) reloads
       * when next shown, with the badge now. A regained thread's open pane subscribes again (the
       * server dropped the topic with the access) and loads afresh; a closed one gets its record
       * and its parent's reply summary back.
       */
      const followThreadAccess = Effect.fnUntraced(function* (
        before: State,
        events: readonly SyncEvent[],
        open: ReadonlySet<string>,
        scope: Scope.Scope,
      ) {
        const { lost, regained } = threadAccessChanges(
          before,
          store.getState(),
          events,
          threadRecoveries,
        );

        if (lost.length === 0 && regained.length === 0) {
          return;
        }

        for (const threadId of lost) {
          threadRecoveries.delete(threadId);
          searchMutations.forgetThread(threadId);
        }

        mutations.markActivityStale();
        yield* Effect.forkIn(refreshUnreadCount(), scope);

        for (const threadId of regained) {
          const topic = threadTopic(threadId);
          // Supersede the pre-grant requests before resubscribing can yield to their answers.
          const load = beginThreadLoad(threadId, pendingThreadFocus(threadId));

          threadRecoveries.set(threadId, load);

          const finishRecovery = Effect.sync(() => {
            if (threadRecoveries.get(threadId) === load) threadRecoveries.delete(threadId);
          });

          if (open.has(topic)) {
            mutations.setThreadPaneLoading(threadId);
            yield* topics.forgetRejected(topic);
            yield* Effect.forkIn(
              resyncThread(threadId, load).pipe(
                Effect.catch((error) =>
                  Effect.sync(() => {
                    if (isLatestThreadLoad(threadId, load)) mutations.setThreadPageFailed(threadId);
                  }).pipe(
                    Effect.andThen(
                      Effect.logWarning(`sync: ${topic} reload failed`, error.message),
                    ),
                  ),
                ),
                Effect.ensuring(finishRecovery),
                Effect.provideContext(api),
              ),
              scope,
            );
          } else {
            const read = captureWorkRead(store.getState());

            yield* Effect.forkIn(
              refetchThread(threadId).pipe(
                Effect.tap((detail) =>
                  Effect.sync(() => {
                    if (detail !== null) mutations.regainedThread(detail, read);
                  }),
                ),
                Effect.catch((error) =>
                  Effect.logWarning(`sync: ${topic} reload failed`, error.message),
                ),
                Effect.ensuring(finishRecovery),
                Effect.provideContext(api),
              ),
              scope,
            );
          }
        }
      });

      /** Applies batch events past the cursor in one store commit, then advances the cursor. */
      const applyEvents = Effect.fnUntraced(function* (
        events: readonly SyncEvent[],
        scope: Scope.Scope,
      ) {
        // The run is stopping for another sign-in: whatever is left of the socket isn't ours.
        if (yield* Deferred.isDone(signedOut)) {
          return;
        }

        const point = yield* cursor.get;
        const covered = yield* Ref.get(snapshotThrough);
        const activitySnapshot = yield* Ref.get(activitySnapshotThrough);

        const activityCovered =
          activitySnapshot.generation === store.getState().activity.generation
            ? activitySnapshot.through
            : Number.NEGATIVE_INFINITY;

        const fresh: SyncEvent[] = [];
        const start = point?.seq ?? Number.NEGATIVE_INFINITY;
        let seq = start;

        for (const event of events) {
          if (event.seq > seq) {
            seq = event.seq;

            const through =
              event.type === "activity.item" ||
              event.type === "activity.removed" ||
              event.type === "activity.read"
                ? activityCovered
                : covered;

            if (!(event.seq <= through && SNAPSHOT_EVENTS.has(event.type))) {
              fresh.push(event);
            }
          }
        }

        if (seq === start) {
          return;
        }

        if (fresh.length === 0) {
          yield* cursor.set({ epoch: point?.epoch ?? "", seq });

          return;
        }

        // Someone else's ignore list: another sign-in. Nothing of theirs lands on this page.
        if (
          fresh.some(
            (event) => event.type === "blocks.updated" && signedInElsewhere(event.data.viewerId),
          )
        ) {
          yield* leaveForNewSignIn;

          return;
        }

        const now = yield* Clock.currentTimeMillis;

        for (const event of fresh) {
          if (event.type === "settings.updated") {
            applySettingsSnapshot(event.data);
          }
        }

        const before = store.getState();

        mutations.applyEvents(fresh, now);

        if (fresh.some((event) => event.type === "blocks.updated")) {
          yield* Effect.forkIn(resync(scope, ["user"]), scope);
        }

        emitSyncEvents(fresh, yield* Ref.get(replayThrough));
        const open = new Set(yield* topics.subscribed);

        const workIds = new Set(
          fresh.flatMap((event) =>
            event.type === "thread.updated" &&
            open.has(`thread:${event.data.id}`) &&
            workDetailStale(store.getState(), event.data.id)
              ? [event.data.id]
              : [],
          ),
        );

        for (const threadId of workIds) {
          yield* Effect.forkIn(refreshWork(threadId).pipe(Effect.provideContext(api)), scope);
        }

        yield* followThreadAccess(before, fresh, open, scope);

        const unplaced = unreadsToReconcile(before, store.getState(), fresh);

        if (unplaced.length > 0) {
          yield* Effect.forkIn(
            Effect.forEach(
              unplaced,
              (threadId) =>
                reconcileMembership(threadId).pipe(
                  Effect.catch((error) =>
                    Effect.logWarning(
                      `sync: thread ${threadId} membership check failed`,
                      error.message,
                    ),
                  ),
                ),
              { concurrency: 4, discard: true },
            ).pipe(Effect.provideContext(api)),
            scope,
          );
        }

        const refreshes = roomRefreshIds(fresh)
          .map((roomId) => ({
            roomId,
            revision: invalidateRoom(roomId),
          }))
          .filter(({ roomId }) => {
            const view = store.getState().rooms[roomId];

            // A revocation can arrive before the first GET installs detail. Refresh anyway.
            return view?.detail != null || view?.status === "loading";
          });

        if (refreshes.length > 0) {
          yield* Effect.forkIn(
            Effect.forEach(refreshes, ({ roomId, revision }) => refreshRoom(roomId, revision), {
              concurrency: 4,
            }),
            scope,
          );
        }

        yield* cursor.set({ epoch: point?.epoch ?? "", seq });

        const missing = unknownAuthors(fresh);

        if (missing.length > 0) {
          yield* Effect.forkIn(fetchUsers(missing), scope);
        }
      });

      const welcome = Effect.fnUntraced(function* (
        frame: Extract<ServerFrame, { t: "welcome" }>,
        scope: Scope.Scope,
      ) {
        // A resume is accepted on its epoch and sequence alone: a socket opened under another
        // sign-in replays that account's events. Nothing of theirs lands, not even the cursor.
        // A server from before `viewerId` (mid rolling deploy) sends none: taken unchecked, as
        // before, rather than reloading in a loop.
        if (frame.viewerId !== undefined && signedInElsewhere(frame.viewerId)) {
          yield* leaveForNewSignIn;

          return;
        }

        yield* Ref.set(replayThrough, frame.replayThrough);
        const point = yield* cursor.get;
        const afterReload = yield* Ref.getAndSet(restored, false);

        const newEpoch = point?.epoch !== frame.epoch;

        // The epoch fence relies on restores restarting the server (docs/backups.md, "Restore onto the VM").
        // A page's first welcome has no earlier epoch to restart from, so in-flight settings loads stay valid.
        if (newEpoch && point !== null) beginSettingsEpoch();
        mutations.beginActivityGeneration(newEpoch);
        yield* Ref.set(activitySnapshotThrough, {
          generation: store.getState().activity.generation,
          through: Number.NEGATIVE_INFINITY,
        });

        if (frame.resumed && point !== null) {
          yield* cursor.set({ epoch: frame.epoch, seq: point.seq });

          // The stored cursor predates the page reload. Refetch after every replayed event
          // happened, then skip sidebar and activity events the fresh snapshots cover.
          if (afterReload && frame.replayThrough > point.seq) {
            yield* resync(scope, ["user"], frame.replayThrough, frame.replayThrough);
          } else if (yield* Ref.get(userResyncStale)) {
            // Replay covers events missed while away, but not a resync read that never landed.
            yield* Effect.forkIn(resync(scope, ["user"], frame.replayThrough), scope);
          } else {
            yield* Effect.forkChild(refreshUnreadCount(frame.replayThrough));

            const viewerId = store.getState().me?.user.id ?? store.getState().boot?.user.id ?? null;

            if (viewerId !== null) {
              yield* Effect.forkIn(refreshPresence(viewerId), scope);
            }

            if (frame.replayThrough > point.seq) {
              yield* Ref.set(replayOwed, true);
            } else {
              mutations.setSidebarCaughtUp(true);
            }

            // Nor a snapshot that never landed: a reloaded page starts without one.
            const { ignores } = store.getState();

            if (ignores.snapshot === null || ignoresStale(ignores)) {
              yield* requestBlocks;
            }
          }

          return;
        }

        yield* cursor.set({ epoch: frame.epoch, seq: frame.seq });
        // Nothing replays: a snapshot request stuck from before can't vouch for what was missed.
        yield* restartBlocks;
        yield* resync(scope, ["user", ...(yield* topics.subscribed)], frame.seq);
      });

      /**
       * The cursor has reached the welcome's `replayThrough`. The server splits a replay into
       * batches that can land in separate groups, and sends it in sequence order ahead of anything
       * live. Replay leaves out events not meant for this viewer, so the last ones may never
       * come: then the next live event, or a ping, says the replay is done.
       */
      const replayApplied = Effect.gen(function* () {
        const point = yield* cursor.get;

        return point !== null && point.seq >= (yield* Ref.get(replayThrough));
      });

      /**
       * Handles one coalesced group of frames, in order: batch events gather into one commit,
       * flushed before any other frame. Returns `bye`'s `reconnect`, or `null` to keep going.
       */
      const handleFrames = Effect.fnUntraced(function* (
        frames: readonly ServerFrame[],
        scope: Scope.Scope,
        welcomed: Ref.Ref<boolean>,
      ) {
        let events: SyncEvent[] = [];
        /** The server pings only after silence, so a resume's replay has all been sent. */
        let pinged = false;

        const flush = Effect.suspend(() => {
          const batch = events;

          events = [];

          return applyEvents(batch, scope);
        });

        for (const frame of frames) {
          // Until this connection's welcome says whose it is, nothing it carries is applied.
          if ((frame.t === "batch" || frame.t === "resync") && !(yield* Ref.get(welcomed))) {
            yield* Effect.logWarning(`sync: dropped a ${frame.t} sent before the welcome`);
            continue;
          }

          switch (frame.t) {
            case "batch":
              events.push(...frame.events);
              break;
            case "ping":
              pinged = true;
              break;
            case "welcome":
              yield* flush;
              pinged = false;
              yield* welcome(frame, scope);

              // Answered for someone else: stop reading, with no reconnect, and let `run` reload.
              if (yield* Deferred.isDone(signedOut)) {
                return false;
              }

              yield* Ref.set(welcomed, true);
              break;
            case "resync":
              yield* flush;
              yield* resync(scope, frame.topics);
              break;
            case "bye":
              yield* flush;

              return frame.reconnect;
          }
        }

        yield* flush;

        if ((yield* Ref.get(replayOwed)) && (pinged || (yield* replayApplied))) {
          yield* Ref.set(replayOwed, false);
          mutations.setSidebarCaughtUp(true);
        }

        return null;
      });

      /**
       * While this connection's sidebar read keeps failing, reads it again with the reconnect
       * backoff, or at once when the tab is shown or back online. Ends with the connection.
       */
      const retrySidebarRead = Effect.fnUntraced(function* (
        connection: number,
        scope: Scope.Scope,
      ) {
        const failing = Effect.map(Ref.get(sidebarReadFailed), (failed) => failed === connection);

        while (true) {
          yield* Queue.take(sidebarRetryWanted);

          const step = yield* Schedule.toStep(reconnectSchedule);

          while (yield* failing) {
            const [, delay] = yield* Effect.orDie(step(yield* Clock.currentTimeMillis, undefined));

            yield* Effect.raceFirst(
              Effect.sleep(delay),
              Effect.asVoid(Stream.runHead(lifecycle.wakeups)),
            );

            // Another read (a server `resync`) may have landed meanwhile.
            if (yield* failing) {
              yield* resync(scope, ["user"]);
            }
          }
        }
      });

      const greet = (sender: SyncSender) =>
        Effect.gen(function* () {
          const resume = yield* cursor.get;
          const subscribed = [...(yield* topics.subscribed)];
          const { active, activeAgeSecs } = yield* presence.helloActive;

          const hello: Extract<ClientFrame, { t: "hello" }> = {
            t: "hello",
            v: 1,
            resume,
            topics: subscribed,
            deviceClass: browserDeviceClass(),
            active,
          };

          if (activeAgeSecs !== undefined) hello.activeAgeSecs = activeAgeSecs;

          yield* sender.send(hello);
          // The `hello` decides: input arriving since must not read rooms an idle hello held back.
          yield* presence.greet(sender, active);
        });

      /**
       * One connection, start to end. Records when it opened in `openedAt`; returns whether to
       * reconnect (`false` only after `bye{reconnect:false}`).
       */
      const session = (openedAt: Ref.Ref<number | null>, scope: Scope.Scope) =>
        Effect.scoped(
          Effect.gen(function* () {
            const connection = yield* socket.connect;

            // Detach before the socket's own finalizers run.
            yield* Effect.addFinalizer(() => link.detach);
            yield* link.attach(connection, greet);
            yield* Ref.set(openedAt, yield* Clock.currentTimeMillis);
            const connectionId = yield* Ref.updateAndGet(connections, (count) => count + 1);

            yield* Ref.set(replayOwed, false);
            yield* Effect.forkScoped(retrySidebarRead(connectionId, scope));
            yield* setConnection("online");

            const bye = yield* Ref.make<boolean | null>(null);
            /** This connection's welcome decoded and passed the viewer check. */
            const welcomed = yield* Ref.make(false);

            yield* connection.incoming.pipe(
              Stream.timeoutOrElse({
                duration: SILENCE_LIMIT_MS,
                orElse: () => Stream.fail(new SyncSocketError({ reason: "silent" })),
              }),
              Stream.groupedWithin(COALESCE_MAX, COALESCE_WINDOW),
              Stream.runForEachWhile((frames) =>
                handleFrames(frames, scope, welcomed).pipe(
                  Effect.tap((reconnect) => Ref.set(bye, reconnect)),
                  Effect.map((reconnect) => reconnect === null),
                ),
              ),
            );

            return (yield* Ref.get(bye)) ?? true;
          }),
        ).pipe(
          Effect.catchTag("SyncSocketError", (error) =>
            Effect.as(Effect.logDebug("sync: connection ended", error.reason), true),
          ),
        );

      const connectLoop = Effect.fnUntraced(function* (scope: Scope.Scope) {
        let step = yield* Schedule.toStep(reconnectSchedule);

        yield* setConnection("connecting");

        while (true) {
          const openedAt = yield* Ref.make<number | null>(null);
          const reconnect = yield* session(openedAt, scope);

          if (!reconnect) {
            yield* setConnection("offline");

            return;
          }

          // Shown while waiting out the backoff, not only once the next dial starts.
          yield* setConnection("reconnecting");

          const now = yield* Clock.currentTimeMillis;
          const opened = yield* Ref.get(openedAt);

          if (opened !== null && now - opened >= STABLE_AFTER_MS) {
            step = yield* Schedule.toStep(reconnectSchedule);
          }

          const [, delay] = yield* Effect.orDie(step(now, undefined));

          // Back online or shown again: skip the rest of the wait.
          yield* Effect.raceFirst(
            Effect.sleep(delay),
            Effect.asVoid(Stream.runHead(lifecycle.wakeups)),
          );
        }
      });

      /**
       * Drops typing entries and tombstones exactly when they lapse: sleeps until the soonest
       * expiry, waking early whenever either map changes (a new typist may lapse sooner).
       */
      const expire = Effect.gen(function* () {
        const changed = yield* Queue.sliding<void>(1);

        yield* Effect.acquireRelease(
          Effect.sync(() =>
            store.subscribe((state, previous) => {
              if (state.typing !== previous.typing || state.tombstones !== previous.tombstones) {
                Queue.offerUnsafe(changed, undefined);
              }
            }),
          ),
          (unsubscribe) => Effect.sync(unsubscribe),
        );

        while (true) {
          const now = yield* Clock.currentTimeMillis;

          mutations.prune(now);
          // Prune's own change is already applied; only later changes should wake the wait.
          yield* Queue.clear(changed);

          const soonest = nextExpiry(store.getState());
          const wake = Queue.take(changed);

          yield* soonest === null
            ? wake
            : Effect.raceFirst(Effect.sleep(Math.max(0, soonest - now)), wake);
        }
      });

      /**
       * Whenever the sidebar gains a room, every activity list reloads when next shown (at once
       * if shown now) and the badge refreshes. Rooms landing close together refresh once.
       */
      const followRooms = Effect.gen(function* () {
        const grew = yield* Queue.sliding<void>(1);

        yield* Effect.acquireRelease(
          Effect.sync(() =>
            store.subscribe((state, previous) => {
              if (roomsAdded(previous.sidebar, state.sidebar)) {
                Queue.offerUnsafe(grew, undefined);
              }
            }),
          ),
          (unsubscribe) => Effect.sync(unsubscribe),
        );

        while (true) {
          yield* Queue.take(grew);
          mutations.markActivityStale();
          yield* refreshUnreadCount();
        }
      });

      const run = Effect.gen(function* () {
        yield* Effect.scoped(
          Effect.gen(function* () {
            const scope = yield* Effect.scope;

            // A reply read outside the engine (settings, a profile) that finds another sign-in
            // stops this run the same way, so the reload still waits for everything to end.
            yield* Effect.acquireRelease(
              Effect.sync(() => stopRunForNewSignIn(() => Effect.runSync(leaveForNewSignIn))),
              (release) => Effect.sync(release),
            );
            yield* Effect.forkIn(Effect.scoped(expire), scope);
            yield* Effect.forkIn(Effect.scoped(followRooms), scope);
            yield* Effect.forkIn(followBlocks, scope);
            yield* Effect.forkIn(presence.run, scope);
            yield* Effect.raceFirst(connectLoop(scope), Deferred.await(signedOut));
          }),
        );

        // Everything above has stopped (socket, fetches, retries): nothing more renders or
        // persists for the last person before the page loads as the new one.
        if (yield* Deferred.isDone(signedOut)) {
          reloadForNewSignIn();
        }
      });

      return Engine.of({ run });
    }),
  );
}
