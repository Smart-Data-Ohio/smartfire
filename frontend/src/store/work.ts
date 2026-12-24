/**
 * Work tracking in the store (S4). A thread's work facts live on the thread itself
 * (`state.threads[id].work`, kept by `thread.updated`); this slice holds each open pane's
 * `WorkDetail`, the facts that detail was loaded with, the writes in flight and their overlays,
 * and the work list per filter. List membership reloads when shown again; loaded rows follow
 * live work facts. Server revisions order the thread fields and the owner (at a tie, a cleared
 * owner wins: user deletion is the only owner change that keeps the revision), while local
 * observations order untimestamped tracking absence, owner eligibility, assignment choices and
 * links.
 */
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import type { WorkDetail } from "../gen/WorkDetail.ts";
import type { WorkFacts } from "../gen/WorkFacts.ts";
import type { WorkFilter } from "../gen/WorkFilter.ts";
import type { WorkLink } from "../gen/WorkLink.ts";
import type { WorkList } from "../gen/WorkList.ts";
import type { WorkListRow } from "../gen/WorkListRow.ts";
import type { WorkStatus } from "../gen/WorkStatus.ts";
import { nextObservation, observationOf } from "../lib/request-observation.ts";
import { mergeSteps, withAgentBadges } from "./agents.ts";
import type { LoadStatus, Thread } from "./model.ts";
import { mergeUserList } from "./ordering.ts";
import { landsOver, mergeRevision } from "./revision.ts";
import type { State } from "./state.ts";
import { loadThreadDetail, removedSince, revive, upsertThread } from "./threads.ts";

/** One filter's work list. */
export interface WorkListState {
  readonly status: LoadStatus;
  /** Most recently updated first, as the server sent them. */
  readonly rows: readonly WorkListRow[];
  /** How many pages `rows` are, so a reload reads as many. */
  readonly pages: number;
  /** The `before` cursor for the next page; `null` when the last page is loaded. */
  readonly nextCursor: string | null;
  /** A next page is on its way. */
  readonly loadingMore: boolean;
  /** Why the list couldn't be read again; the rows shown may be old. */
  readonly error: string | null;
  /** Why the next page didn't load. */
  readonly moreError: string | null;
  /** Bumped by every load; older replies still merge records but cannot replace this list. */
  readonly generation: number;
}

interface WorkOverlay {
  readonly fields: WorkFields;
  readonly before: WorkFacts | null;
  readonly shown: WorkFacts | null;
  readonly confirmed: WorkFacts | null;
}

interface WorkFields {
  readonly tracking: number;
  readonly owner: number;
  readonly ownerActive: number;
  readonly choices: number;
  readonly links: number;
  readonly tags: number;
  readonly messageCount: number;
}

export interface WorkSlice {
  /** By thread id: the open pane's work section; absent while untracked or not loaded. */
  readonly details: Readonly<Record<number, WorkDetail>>;
  /** By thread id: the facts the held detail goes with (`null`: loaded untracked). */
  readonly heldFacts: Readonly<Record<number, WorkFacts | null>>;
  /** By thread id: work writes on their way (no refetch while any is). */
  readonly writes: Readonly<Record<number, number>>;
  readonly lists: Readonly<Partial<Record<WorkFilter, WorkListState>>>;
  /** Each pending write keeps its base revision, displayed copy and latest confirmed fields. */
  readonly overlays: Readonly<Record<number, WorkOverlay>>;
  /** Tracking absence, owner identity/eligibility, choices and links can change without a revision. */
  readonly fields: Readonly<Record<number, WorkFields>>;
}

/** A read captures only fields outside WorkFacts.updatedAt, never record freshness. */
export interface WorkRead {
  /** The request's send order; it also orders the memberships replies bring (see `membershipCurrent`). */
  readonly at: number;
  readonly since: number;
  /** The `membershipClock` when the request was sent (see `membershipCurrent`). */
  readonly mark: number;
  readonly threads: State["threads"];
  /** Per-thread overrides for a reply's own tracking intent. */
  readonly fields: WorkSlice["fields"];
}

export const emptyWork: WorkSlice = {
  details: {},
  heldFacts: {},
  writes: {},
  lists: {},
  overlays: {},
  fields: {},
};

const emptyFields: WorkFields = {
  tracking: 0,
  owner: 0,
  ownerActive: 0,
  choices: 0,
  links: 0,
  tags: 0,
  messageCount: 0,
};

export function captureWorkRead(state: State): WorkRead {
  return {
    at: nextObservation(),
    since: state.removalCount,
    mark: state.membershipClock,
    threads: state.threads,
    fields: {},
  };
}

function withWork(state: State, change: Partial<WorkSlice>): State {
  return { ...state, work: { ...state.work, ...change } };
}

function withoutOverlay(state: State, threadId: number): State {
  const { [threadId]: _overlay, ...overlays } = state.work.overlays;

  return withWork(state, { overlays });
}

function showFacts(
  state: State,
  thread: Thread,
  observations: {
    readonly at?: number;
    readonly read?: WorkRead | undefined;
    readonly absence?: boolean;
    readonly owner?: boolean;
    readonly eligibility?: boolean;
    readonly links?: boolean;
    readonly tags?: boolean;
    readonly messageCount?: boolean;
  } = {},
): State {
  const before = state.threads[thread.id]?.work ?? null;
  const at = observations.at ?? nextObservation();

  const mark = (field: keyof WorkFields) =>
    observations.read?.fields[thread.id]?.[field] ?? observations.read?.at ?? at;

  const fields = state.work.fields[thread.id] ?? emptyFields;
  const users = mergeUserList(state.users, thread.work?.owner == null ? [] : [thread.work.owner]);
  const next = upsertThread({ ...state, users }, thread);
  const lists = { ...next.work.lists };

  for (const filter of WORK_FILTERS) {
    const list = lists[filter];

    if (list !== undefined) {
      lists[filter] = {
        ...list,
        rows: list.rows.map((row) =>
          row.thread.id === thread.id
            ? { ...row, thread: { ...row.thread, work: thread.work } }
            : row,
        ),
      };
    }
  }

  return withWork(next, {
    lists,
    fields: {
      ...next.work.fields,
      [thread.id]: {
        // A newer tracked revision also supersedes a held, untimestamped absence snapshot.
        tracking:
          observations.absence === true ||
          (before === null) !== (thread.work === null) ||
          (before !== null && thread.work !== null && thread.work.updatedAt > before.updatedAt)
            ? Math.max(fields.tracking, mark("tracking"))
            : fields.tracking,
        owner:
          observations.owner === true || before?.owner?.id !== thread.work?.owner?.id
            ? Math.max(fields.owner, mark("owner"))
            : fields.owner,
        choices: fields.choices,
        ownerActive:
          observations.eligibility === true ||
          before?.owner?.id !== thread.work?.owner?.id ||
          before?.ownerActive !== thread.work?.ownerActive
            ? Math.max(fields.ownerActive, mark("ownerActive"))
            : fields.ownerActive,
        tags:
          observations.tags === true ||
          JSON.stringify(before?.tags ?? []) !== JSON.stringify(thread.work?.tags ?? [])
            ? Math.max(fields.tags, mark("tags"))
            : fields.tags,
        messageCount:
          observations.messageCount === true || before?.messageCount !== thread.work?.messageCount
            ? Math.max(fields.messageCount, mark("messageCount"))
            : fields.messageCount,
        links:
          observations.links === true || !sameLinks(before?.links ?? [], thread.work?.links ?? [])
            ? Math.max(fields.links, mark("links"))
            : fields.links,
      },
    },
  });
}

/** Only status/assignment fields changed locally overlay the confirmed copy. */
function overlayFacts(overlay: WorkOverlay, confirmed: WorkFacts | null): WorkFacts | null {
  const { before, shown } = overlay;

  if (before === null || shown === null || confirmed === null) {
    return shown;
  }

  if (confirmed === before) {
    return shown;
  }

  return {
    ...confirmed,
    status: shown.status === before.status ? confirmed.status : shown.status,
    owner: shown.owner === before.owner ? confirmed.owner : shown.owner,
    ownerActive:
      shown.owner?.id === before.owner?.id && shown.ownerActive === before.ownerActive
        ? confirmed.ownerActive
        : shown.ownerActive,
  };
}

function mergedFacts(state: State, thread: Thread, event: boolean, read?: WorkRead) {
  const id = thread.id;
  const overlay = state.work.overlays[id];
  const stored = overlay === undefined ? state.threads[id]?.work : overlay.confirmed;
  const incoming = thread.work;
  const fields = state.work.fields[id] ?? emptyFields;
  const at = read?.at ?? observationOf(incoming ?? thread) ?? nextObservation();
  const mark = (field: keyof WorkFields) => read?.fields[id]?.[field] ?? at;
  const trackingCurrent = mark("tracking") > fields.tracking;

  // Every owner write advances the thread revision, so the newer revision's owner wins. User
  // deletion clears the owner without touching it, and it is the only change that can: at an
  // equal revision a cleared owner is the later state, whichever read observed it first.
  // Observations only order copies of the same owner. None of this needs unique revisions.
  const ownerCurrent =
    stored == null || incoming === null
      ? mark("owner") > fields.owner
      : incoming.updatedAt !== stored.updatedAt
        ? incoming.updatedAt > stored.updatedAt
        : incoming.owner === null || stored.owner === null
          ? incoming.owner === null
          : incoming.owner.id === stored.owner.id && mark("owner") > fields.owner;

  const eligibilityCurrent = mark("ownerActive") > fields.ownerActive;
  const linksCurrent = mark("links") > fields.links;
  const tagsCurrent = mark("tags") > fields.tags;
  const countCurrent = mark("messageCount") > fields.messageCount;

  let confirmed = stored ?? null;
  let observedOwner = false;
  let observedEligibility = false;
  let observedLinks = false;

  if (incoming === null) {
    if (event || (trackingCurrent && overlay === undefined)) {
      confirmed = null;
    }
  } else if (stored != null || trackingCurrent) {
    confirmed = mergeRevision(stored, incoming);

    observedOwner = ownerCurrent;

    const owner = ownerCurrent ? incoming.owner : (stored?.owner ?? null);

    const canonicalOwner =
      owner === null
        ? null
        : (withAgentBadges(
            [mergeUserList(state.users, [owner])[owner.id] ?? owner],
            state.agents.statuses,
          )[0] ?? owner);

    confirmed =
      confirmed.owner === canonicalOwner ? confirmed : { ...confirmed, owner: canonicalOwner };

    // Link rows can change without advancing the thread's work revision.
    observedLinks = linksCurrent;

    const links = linksCurrent ? incoming.links : (stored?.links ?? confirmed.links);

    confirmed = confirmed.links === links ? confirmed : { ...confirmed, links };

    confirmed = {
      ...confirmed,
      tags: tagsCurrent ? incoming.tags : (stored?.tags ?? incoming.tags),
      messageCount: countCurrent
        ? incoming.messageCount
        : (stored?.messageCount ?? incoming.messageCount),
    };

    // Eligibility belongs to the selected owner, never to a rejected owner snapshot.
    const matchesIncoming = confirmed.owner?.id === incoming.owner?.id;
    observedEligibility = matchesIncoming && eligibilityCurrent;

    const ownerActive =
      confirmed.owner === null
        ? false
        : matchesIncoming && eligibilityCurrent
          ? incoming.ownerActive
          : stored?.owner?.id === confirmed.owner.id
            ? stored.ownerActive
            : confirmed.ownerActive;

    confirmed = confirmed.ownerActive === ownerActive ? confirmed : { ...confirmed, ownerActive };
  }

  const pending =
    overlay !== undefined &&
    (incoming === null
      ? !event
      : confirmed === null ||
        (overlay.before !== null && incoming.updatedAt <= overlay.before.updatedAt));

  return {
    at,
    facts: pending ? overlayFacts(overlay, confirmed) : confirmed,
    pending,
    confirmed,
    observedOwner,
    observedEligibility,
    observedLinks,
    observedTags: incoming !== null && tagsCurrent,
    observedCount: incoming !== null && countCurrent,
    observedAbsence: incoming === null && !pending && (event || trackingCurrent),
  };
}

/** Every event, read and list merges the same server record. */
export function receiveWorkThread(
  state: State,
  thread: Thread,
  read?: WorkRead,
  source: "event" | "read" = "event",
): State {
  if (state.removedThreads[thread.id] !== undefined) return state;

  const result = mergedFacts(state, thread, source === "event", read);
  const overlay = state.work.overlays[thread.id];

  const next =
    result.pending && overlay !== undefined
      ? withWork(state, {
          overlays: {
            ...state.work.overlays,
            [thread.id]: { ...overlay, confirmed: result.confirmed },
          },
        })
      : withoutOverlay(state, thread.id);

  const held = state.threads[thread.id];
  const captured = read?.threads[thread.id];

  const record =
    read !== undefined && held !== undefined && held !== captured
      ? {
          ...thread,
          name: held.name !== captured?.name ? held.name : thread.name,
          status: held.status !== captured?.status ? held.status : thread.status,
          parentMessageId:
            held.parentMessageId !== captured?.parentMessageId
              ? held.parentMessageId
              : thread.parentMessageId,
          autoArchiveAfterMinutes:
            held.autoArchiveAfterMinutes !== captured?.autoArchiveAfterMinutes
              ? held.autoArchiveAfterMinutes
              : thread.autoArchiveAfterMinutes,
          lastActivityAt:
            held.lastActivityAt !== captured?.lastActivityAt
              ? held.lastActivityAt
              : thread.lastActivityAt,
          replyCount:
            held.replyCount !== captured?.replyCount ? held.replyCount : thread.replyCount,
        }
      : thread;

  return showFacts(
    next,
    { ...record, work: result.facts },
    {
      at: result.at,
      read,
      absence: result.observedAbsence,
      owner: result.observedOwner,
      eligibility: result.observedEligibility,
      links: result.observedLinks,
      tags: result.observedTags,
      messageCount: result.observedCount,
    },
  );
}

/** Thread permissions and membership land independently of the work record. */
export function loadWorkThreadDetail(
  state: State,
  detail: ThreadDetail,
  read?: WorkRead,
  since = read?.since ?? state.removalCount,
): State {
  const id = detail.thread.id;

  if (removedSince(state, id, since)) return state;

  const users = mergeUserList(state.users, detail.users);

  const next = receiveWorkThread(
    { ...revive(state, id, since), users },
    detail.thread,
    read,
    "read",
  );

  const thread = next.threads[id] ?? detail.thread;

  const merged = mergeWorkDetail(
    loadThreadDetail(next, { ...detail, thread }, since, read),
    detail,
    read,
  );

  const pane = merged.threadPanes[id];

  return pane === undefined
    ? merged
    : {
        ...merged,
        threadPanes: {
          ...merged.threadPanes,
          [id]: {
            ...pane,
            work: merged.work.details[id] ?? null,
            workFacts: merged.work.heldFacts[id] ?? null,
          },
        },
      };
}

/** The filters, in the work page's tab order. */
export const WORK_FILTERS: readonly WorkFilter[] = ["open", "done", "all", "agents", "boards"];

export const emptyWorkList: WorkListState = {
  status: "idle",
  rows: [],
  pages: 0,
  nextCursor: null,
  loadingMore: false,
  error: null,
  moreError: null,
  generation: 0,
};

/** One filter's list, or an empty one never loaded. */
export function workListOf(state: State, filter: WorkFilter): WorkListState {
  return state.work.lists[filter] ?? emptyWorkList;
}

function sameLink(a: WorkLink, b: WorkLink): boolean {
  return (
    a.id === b.id &&
    a.kind === b.kind &&
    a.label === b.label &&
    a.url === b.url &&
    a.pullRequestState === b.pullRequestState &&
    a.title === b.title &&
    a.eventStartsAt === b.eventStartsAt &&
    a.eventTimeZone === b.eventTimeZone &&
    a.eventCancelled === b.eventCancelled
  );
}

function sameLinks(a: readonly WorkLink[], b: readonly WorkLink[]): boolean {
  return (
    a.length === b.length &&
    a.every((link, index) => {
      const other = b[index];

      return other !== undefined && sameLink(link, other);
    })
  );
}

/** Whether two copies have the same revision and displayed work facts, links included. */
export function sameWorkFacts(a: WorkFacts | null, b: WorkFacts | null): boolean {
  if (a === null || b === null) {
    return a === b;
  }

  return (
    a.updatedAt === b.updatedAt &&
    a.status === b.status &&
    (a.owner?.id ?? null) === (b.owner?.id ?? null) &&
    a.ownerActive === b.ownerActive &&
    a.runUrl === b.runUrl &&
    a.resultUpdatedAt === b.resultUpdatedAt &&
    a.messageCount === b.messageCount &&
    a.tags.length === b.tags.length &&
    a.tags.every((tag, index) => tag === b.tags[index]) &&
    sameLinks(a.links, b.links)
  );
}

/**
 * Whether the pane's loaded work detail is behind the live facts. Writes and overlays defer
 * refetching; owner eligibility and links do not change the result or history it holds.
 */
export function workDetailStale(state: State, threadId: number): boolean {
  const held = state.work.heldFacts[threadId];
  const live = state.threads[threadId]?.work;

  return (
    held !== undefined &&
    live !== undefined &&
    (state.work.writes[threadId] ?? 0) === 0 &&
    state.work.overlays[threadId] === undefined &&
    !sameWorkFacts(
      held === null || live === null
        ? held
        : {
            ...held,
            ownerActive: live.ownerActive,
            links: live.links,
            tags: live.tags,
            messageCount: live.messageCount,
          },
      live,
    )
  );
}

/** Result/history use the work revision; steps have their own independent revisions. */
function mergeWorkDetail(state: State, detail: ThreadDetail, read?: WorkRead): State {
  const id = detail.thread.id;
  const held = state.work.details[id];
  const incoming = detail.thread.work;
  const live = state.threads[id]?.work;
  const heldFacts = state.work.heldFacts[id];
  const fields = state.work.fields[id] ?? emptyFields;
  const at = read?.fields[id]?.choices ?? read?.at ?? observationOf(detail) ?? nextObservation();
  const choicesCurrent = at > fields.choices;
  const choices = choicesCurrent ? detail.work : held;

  const next =
    choicesCurrent && detail.work !== null
      ? withWork(state, {
          fields: { ...state.work.fields, [id]: { ...fields, choices: at } },
        })
      : state;

  const accepted =
    state.work.overlays[id] === undefined &&
    (incoming === null
      ? live == null
      : live != null && landsOver(live, incoming) && landsOver(heldFacts, incoming));

  const steps = mergeSteps(held?.steps ?? [], detail.work?.steps ?? []);

  if (!accepted) {
    if (held === undefined) {
      // The first detail was overtaken by an event; remember that its content is incomplete.
      return next.work.overlays[id] === undefined
        ? withWork(next, {
            heldFacts: { ...state.work.heldFacts, [id]: incoming },
          })
        : next;
    }

    return withWork(next, {
      details: {
        ...state.work.details,
        [id]: {
          ...held,
          steps: [...steps],
          ownerCandidates: choices?.ownerCandidates ?? held.ownerCandidates,
          handoffReceivers: choices?.handoffReceivers ?? held.handoffReceivers,
        },
      },
    });
  }

  const { [id]: _old, ...others } = state.work.details;
  const base = detail.work;

  // Assignment candidates depend on current membership, not the work revision.
  return withWork(next, {
    details:
      base === null
        ? others
        : {
            ...others,
            [id]: {
              ...base,
              steps: [...steps],
              ownerCandidates: choices?.ownerCandidates ?? base.ownerCandidates,
              handoffReceivers: choices?.handoffReceivers ?? base.handoffReceivers,
            },
          },
    heldFacts: { ...state.work.heldFacts, [id]: incoming },
  });
}

/** A `ThreadDetail` landed: merge its work section by the same rule as the pane mutation. */
export function landWorkDetail(state: State, detail: ThreadDetail): State {
  return loadWorkThreadDetail(state, detail);
}

/** A work write started (`+1`) or settled (`-1`). */
export function countWorkWrite(state: State, threadId: number, delta: 1 | -1): State {
  const count = Math.max(0, (state.work.writes[threadId] ?? 0) + delta);
  const { [threadId]: _count, ...others } = state.work.writes;

  return withWork(state, { writes: count === 0 ? others : { ...others, [threadId]: count } });
}

/**
 * The facts a status change shows at once: a new status (tracking starts unassigned, with no
 * links), or `null` to stop tracking. A new local record starts below any confirmed revision.
 */
export function optimisticFacts(
  current: WorkFacts | null,
  status: WorkStatus | null,
): WorkFacts | null {
  if (status === null) {
    return null;
  }

  return current === null
    ? {
        status,
        owner: null,
        ownerActive: false,
        runUrl: null,
        resultUpdatedAt: null,
        links: [],
        tags: [],
        messageCount: 0,
        updatedAt: "0001-01-01T00:00:00.000000Z",
      }
    : { ...current, status };
}

/** Show a write's optimistic facts while preserving the confirmed base for merge and rollback. */
export function putWorkFacts(state: State, threadId: number, facts: WorkFacts | null): State {
  const thread = state.threads[threadId];

  if (thread === undefined) {
    return state;
  }

  const next = showFacts(state, { ...thread, work: facts });

  return withWork(next, {
    overlays: {
      ...next.work.overlays,
      [threadId]: {
        before: thread.work,
        shown: facts,
        confirmed: thread.work,
        fields: next.work.fields[threadId] ?? emptyFields,
      },
    },
  });
}

/** A refusal restores only the overlay belonging to this write. */
export function rollbackWork(state: State, threadId: number, shown: WorkFacts | null): State {
  const overlay = state.work.overlays[threadId];
  const thread = state.threads[threadId];

  return overlay?.shown !== shown || thread === undefined
    ? state
    : showFacts(withoutOverlay(state, threadId), { ...thread, work: overlay.confirmed });
}

function workReplyRead(
  read: WorkRead | undefined,
  threadId: number,
  tracking: boolean,
): WorkRead | undefined {
  if (read === undefined || !tracking) {
    return read;
  }

  const captured = read.fields[threadId];
  const replyAt = nextObservation();

  return {
    ...read,
    fields: {
      ...read.fields,
      [threadId]: {
        tracking: replyAt,
        // The owner keeps the request's start: revisions order assignments, not arrival.
        owner: captured?.owner ?? read.at,
        ownerActive: captured?.ownerActive ?? read.at,
        links: captured?.links ?? read.at,
        choices: captured?.choices ?? read.at,
        tags: captured?.tags ?? read.at,
        messageCount: captured?.messageCount ?? read.at,
      },
    },
  };
}

/** Replies confirm ties; ordinary GETs at the base revision leave the overlay in flight. */
export function landWorkReply(
  state: State,
  detail: ThreadDetail,
  shown: WorkFacts | null | undefined,
  read?: WorkRead,
): State {
  const id = detail.thread.id;
  const overlay = state.work.overlays[id];
  const incoming = detail.thread.work;

  if (
    overlay !== undefined &&
    overlay.shown === shown &&
    (incoming === null || landsOver(overlay.before, incoming))
  ) {
    const thread = state.threads[id];

    if (thread !== undefined) {
      state = showFacts(withoutOverlay(state, id), { ...thread, work: overlay.confirmed });

      return loadWorkThreadDetail(state, detail, workReplyRead(read, id, true));
    }
  }

  // Handoffs have no optimistic overlay. Their owner merges by revision like any copy: a newer
  // assignment replaces a pre-write snapshot, and a tied snapshot that cleared the owner stays.
  return loadWorkThreadDetail(state, detail, workReplyRead(read, id, false));
}

function updateList(
  state: State,
  filter: WorkFilter,
  change: (list: WorkListState) => WorkListState,
): State {
  return withWork(state, {
    lists: { ...state.work.lists, [filter]: change(workListOf(state, filter)) },
  });
}

/** The rows of `rows` that `held` doesn't show yet. */
function unlisted(rows: readonly WorkListRow[], held: readonly WorkListRow[]) {
  const shown = new Set(held.map((row) => row.thread.id));

  return rows.filter((row) => !shown.has(row.thread.id));
}

/** A load started: a list never shown says loading; a shown one keeps its rows. */
export function setWorkListLoading(state: State, filter: WorkFilter): State {
  return updateList(state, filter, (list) => ({
    ...list,
    status: list.status === "ready" ? "ready" : "loading",
    loadingMore: false,
    error: null,
    moreError: null,
    generation: list.generation + 1,
  }));
}

/** The next page is on its way. */
export function setWorkListLoadingMore(state: State, filter: WorkFilter): State {
  return updateList(state, filter, (list) => ({ ...list, loadingMore: true, moreError: null }));
}

/** The next page failed: the rows stay, with why. */
export function setWorkListMoreFailed(
  state: State,
  filter: WorkFilter,
  error: string,
  generation: number,
  before: string,
): State {
  return updateList(state, filter, (list) =>
    list.generation === generation && list.nextCursor === before
      ? { ...list, loadingMore: false, moreError: error }
      : list,
  );
}

/** A load failed: a list never shown says so; a shown one keeps its rows and the message. */
export function setWorkListFailed(
  state: State,
  filter: WorkFilter,
  error: string,
  generation: number,
): State {
  return updateList(state, filter, (list) =>
    list.generation === generation
      ? { ...list, status: list.status === "ready" ? "ready" : "error", error }
      : list,
  );
}

/**
 * Merge each row's facts and users; only the current load changes the list's rows. Without `before`
 * the page becomes the list. With it, it's the page after that cursor: it joins the end if that's
 * still the list's next one, without the rows already held (one updated since moved to an earlier
 * page).
 */
export function landWorkList(
  state: State,
  filter: WorkFilter,
  list: WorkList,
  generation: number,
  read?: WorkRead,
  before: string | null = null,
): State {
  const users = mergeUserList(state.users, list.users);

  let next = users === state.users ? state : { ...state, users };

  const since = read?.since ?? state.removalCount;

  const rows = list.threads
    .filter(({ thread }) => !removedSince(state, thread.id, since))
    .map((row) => {
      next = receiveWorkThread(revive(next, row.thread.id, since), row.thread, read, "read");

      return { ...row, thread: next.threads[row.thread.id] ?? row.thread };
    });

  const current = workListOf(state, filter);

  return current.generation !== generation || (before !== null && current.nextCursor !== before)
    ? next
    : updateList(next, filter, (held) => ({
        ...held,
        status: "ready",
        rows: before === null ? rows : [...held.rows, ...unlisted(rows, held.rows)],
        pages: before === null ? 1 : held.pages + 1,
        nextCursor: list.nextCursor,
        loadingMore: false,
        error: null,
        moreError: null,
      }));
}
