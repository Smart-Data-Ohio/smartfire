import type { BoardTagCatalog } from "../gen/BoardTagCatalog.ts";
import type { ConversationName } from "../gen/ConversationName.ts";
import type { HuddlePresence } from "../gen/HuddlePresence.ts";
import type { NotificationSettings } from "../gen/NotificationSettings.ts";
import type { StageState } from "../gen/StageState.ts";
import type { WorkspaceLayout } from "../gen/WorkspaceLayout.ts";
import { type ActivitySlice, emptyActivity } from "./activity.ts";
import { type AgentsSlice, emptyAgents } from "./agents.ts";
import { type ApprovalsSlice, emptyApprovals } from "./approvals.ts";
import type { BoardState } from "./boards.ts";
import { type CardsState, emptyCards } from "./cards.ts";
import { emptyFreshness, type Freshness } from "./freshness.ts";
import { emptyIgnores, type IgnoreSet } from "./ignores.ts";
import { emptyLedger, type LedgerSlice } from "./ledger.ts";
import type {
  Boot,
  ConnectionStatus,
  LoadStatus,
  Me,
  MessageDTO,
  PendingMessage,
  RoomCategory,
  RoomState,
  RoomThreadList,
  SidebarRow,
  Thread,
  ThreadMembership,
  ThreadPaneState,
  Timeline,
  User,
  UserPresence,
} from "./model.ts";
import { emptyOverlay, type SidebarOverlay } from "./organize.ts";
import { noRowTouches, type RowTouches } from "./row-touches.ts";
import { emptySavedList, type SavedListSlice } from "./saved-list.ts";
import { emptyScheduled, type ScheduledSlice } from "./scheduled.ts";
import type { ServerClock } from "./server-clock.ts";
import { emptyWork, type WorkSlice } from "./work.ts";

/**
 * The whole live store. Normalized: every entity lives once, by id; views hold ids. The sync
 * engine writes it from outside React in batches (one `setState` per batch, so one commit), and
 * components read slices through selectors.
 */
export interface State {
  readonly freshness: Freshness;
  readonly boot: Boot | null;
  readonly me: Me | null;
  readonly connection: ConnectionStatus;
  /**
   * The sidebar has caught up with the server on the current connection: its welcome was
   * handled, with the replay or sidebar read it called for. Any connection change clears it, and
   * so does a sidebar resync until its read lands. The app badge is written only while it holds.
   */
  readonly sidebarCaughtUp: boolean;
  /**
   * Another tab signed in as someone else, and the server answered this page as them. Set once and
   * never cleared (only a reload starts over): the store takes no more changes, the API client
   * refuses every request, and the shell gives way to a notice asking for the reload.
   */
  readonly accountChanged: boolean;
  readonly users: Readonly<Record<number, User>>;
  readonly presence: Readonly<Record<number, UserPresence>>;
  /** Monotonic sequence shared by presence reads and live observations. */
  readonly presenceClock: number;
  /** Clock of the latest HTTP presence read started, so idle live heartbeats skip allocation. */
  readonly lastPresenceRead: number;
  /** Latest live observation clock per user, so older HTTP snapshots never overwrite it. */
  readonly presenceLiveAt: Readonly<Record<number, number>>;
  /** Latest HTTP snapshot request generation applied per user. */
  readonly presenceReadAt: Readonly<Record<number, number>>;
  /**
   * Whether the viewer lets each person through Do Not Disturb (`dnd_allowed_users`), by user
   * id, for the people the person pages have seen. Their own table, so not on `users`.
   */
  readonly dndAllowances: Readonly<Record<number, boolean>>;
  /** Who the viewer ignores: the one source of ignore state (`ignores.ts`). */
  readonly ignores: IgnoreSet;
  readonly sidebar: SidebarState;
  /** When the sync path last changed each sidebar row, so an older HTTP reply leaves it be. */
  readonly rowTouches: RowTouches;
  readonly rooms: Readonly<Record<number, RoomState>>;
  readonly messages: Readonly<Record<number, MessageDTO>>;
  readonly timelines: Readonly<Record<number, Timeline>>;
  /** By client message id. */
  readonly pending: Readonly<Record<string, PendingMessage>>;
  /** Pending client message ids per room (root timeline only), oldest first. */
  readonly pendingByRoom: Readonly<Record<number, readonly string[]>>;
  /** Pending client message ids per thread, oldest first. */
  readonly pendingByThread: Readonly<Record<number, readonly string[]>>;
  /** The viewer's saved items: message id to saved item id. */
  readonly saved: Readonly<Record<number, number>>;
  readonly threads: Readonly<Record<number, Thread>>;
  /** The viewer's membership per thread: absent until known, `null` when not a member. */
  readonly threadMemberships: Readonly<Record<number, ThreadMembership | null>>;
  /**
   * Counts changes to memberships made here (reads, unreads, follows, leaves, removals), not
   * replies: a request's mark (`WorkRead.mark`) is the count at send.
   */
  readonly membershipClock: number;
  /**
   * Per thread, the `membershipClock` its membership last changed here at, even when the store
   * held none: a reply to a request sent before then is older than what the store knows, so it
   * doesn't replace it (see `membershipChangedSince`).
   */
  readonly membershipChanges: Readonly<Record<number, number>>;
  /**
   * Per thread, the send order (`WorkRead.at`) of the request whose reply installed the held
   * membership: a reply to a request sent before it doesn't replace it (see `membershipCurrent`).
   */
  readonly membershipReadAt: Readonly<Record<number, number>>;
  readonly threadPanes: Readonly<Record<number, ThreadPaneState>>;
  /** Each open thread's loaded window of replies (the unread fields stay unused). */
  readonly threadTimelines: Readonly<Record<number, Timeline>>;
  readonly boards: Readonly<Record<number, BoardState>>;
  readonly roomThreads: Readonly<Record<number, RoomThreadList>>;
  /** Typists per topic (`room:12`): user id to the time (ms) their entry expires. */
  readonly typing: Readonly<Record<string, Readonly<Record<number, number>>>>;
  /** Deleted message ids and when (ms) their tombstone lapses: a late update can't revive them. */
  readonly tombstones: Readonly<Record<number, number>>;
  /**
   * Deleted thread ids, each with the `removalCount` its removal made: a `thread.created` or
   * `thread.updated` published out of order after the `thread.removed` can't bring the thread
   * back, and neither can an HTTP reply to a request sent before the removal. Only a reply to one
   * sent after it does (see `revive`). At most `MAX_REMOVED_THREADS`, the oldest dropped first.
   */
  readonly removedThreads: Readonly<Record<number, number>>;
  /** How many thread removals this session has seen: a request's `since` is the count at send. */
  readonly removalCount: number;
  /**
   * The newest removal dropped from `removedThreads`: a reply to a request sent before it can't
   * tell whether a thread it shows was removed meanwhile, so it doesn't add threads (see
   * `removedSince`).
   */
  readonly forgottenRemoval: number;
  /**
   * How many `board.automations.changed` events each board has had: an open automations pane
   * refetches when its board's count moves.
   */
  readonly boardAutomationsChanged: Readonly<Record<number, number>>;
  /**
   * Each board's curated tags and tag policy, by room id, as the newest answer had them: the
   * listing, the new-post form, a catalog read or a catalog write.
   */
  readonly boardTagCatalogs: Readonly<Record<number, BoardTagCatalog>>;
  /** Who is in each room's call, by room id; rooms with nobody in their call are absent. */
  readonly huddles: Readonly<Record<number, HuddlePresence>>;
  /** Each loaded stage's roster and live stream, by room id. */
  readonly stages: Readonly<Record<number, StageState>>;
  /** The activity inbox: items, per-tab-and-state lists, the unread badge (S3). */
  readonly activity: ActivitySlice;
  /** The Saved page: saved items and per-filter lists (S3). */
  readonly savedList: SavedListSlice;
  /** Scheduled messages and their lists: pending, past, per room (S3). */
  readonly scheduled: ScheduledSlice;
  /** Names for cross-room rows, by `conversationKey(roomId, threadId)` (S3). */
  readonly conversationNames: Readonly<Record<string, ConversationName>>;
  /** Work detail for open thread panes and the work lists (S4); facts live on threads. */
  readonly work: WorkSlice;
  /** Agents: the directory, profiles and working presence (S4). */
  readonly agents: AgentsSlice;
  /** Agents' approval requests and their per-agent lists (S4). */
  readonly approvals: ApprovalsSlice;
  /** Agents' event ledgers: entries and per-agent lists (S4). */
  readonly ledger: LedgerSlice;
  /** Ballots, votes on their way and per-viewer card previews (see `cards.ts`). */
  readonly cards: CardsState;
}

export interface SidebarState {
  readonly notificationPreferences?: NotificationSettings;
  readonly notificationClock?: number;
  readonly serverClock?: ServerClock;
  readonly status: LoadStatus;
  /** Room ids in the server's order (`LOWER(rooms.name)`). */
  readonly order: readonly number[];
  readonly rows: Readonly<Record<number, SidebarRow>>;
  readonly categories: readonly RoomCategory[];
  /** The shared hierarchy an administrator sets for everyone (store/workspace-layout.ts). */
  readonly workspaceLayout: WorkspaceLayout;
  readonly workspaceLayoutTouchedAt: number;
  /** A shared layout change on its way to the server, drawn instead of `workspaceLayout`. */
  readonly workspaceOverlay: WorkspaceLayout | null;
  readonly placeholderUserIds: readonly number[];
  /**
   * The viewer's note-to-self, shown or hidden, as the snapshot and the rows and details marked
   * `noteToSelf` name it; hiding it keeps the id, so labels elsewhere still say "(you)".
   */
  readonly noteToSelfRoomId: number | null;
  readonly canCreateRooms: boolean;
  /** Organising changes on their way to the server, drawn over the rows (S3, organize.ts). */
  readonly overlay: SidebarOverlay;
}

export const initialState: State = {
  freshness: emptyFreshness,
  boot: null,
  me: null,
  connection: "connecting",
  sidebarCaughtUp: false,
  accountChanged: false,
  users: {},
  presence: {},
  presenceClock: 0,
  lastPresenceRead: 0,
  presenceLiveAt: {},
  presenceReadAt: {},
  dndAllowances: {},
  ignores: emptyIgnores,
  sidebar: {
    status: "idle",
    order: [],
    rows: {},
    categories: [],
    workspaceLayout: { categories: [], rooms: [] },
    workspaceLayoutTouchedAt: 0,
    workspaceOverlay: null,
    placeholderUserIds: [],
    noteToSelfRoomId: null,
    canCreateRooms: false,
    overlay: emptyOverlay,
  },
  rowTouches: noRowTouches,
  rooms: {},
  messages: {},
  timelines: {},
  pending: {},
  pendingByRoom: {},
  pendingByThread: {},
  saved: {},
  threads: {},
  threadMemberships: {},
  membershipClock: 0,
  membershipChanges: {},
  membershipReadAt: {},
  threadPanes: {},
  threadTimelines: {},
  boards: {},
  roomThreads: {},
  typing: {},
  tombstones: {},
  removedThreads: {},
  removalCount: 0,
  forgottenRemoval: 0,
  boardAutomationsChanged: {},
  boardTagCatalogs: {},
  huddles: {},
  stages: {},
  activity: emptyActivity,
  savedList: emptySavedList,
  scheduled: emptyScheduled,
  conversationNames: {},
  work: emptyWork,
  agents: emptyAgents,
  approvals: emptyApprovals,
  ledger: emptyLedger,
  cards: emptyCards,
};

export const emptyTimeline: Timeline = {
  ids: [],
  before: null,
  after: null,
  status: "idle",
  loadingOlder: false,
  loadingNewer: false,
  olderRequest: 0,
  newerRequest: 0,
  unreadFromId: null,
  unreadCount: 0,
  generation: 0,
  arrived: null,
};

/** How long a remote typist stays listed without a refresh. */
export const TYPING_TTL_MS = 6000;

/** How long a deleted message's tombstone holds. */
export const TOMBSTONE_TTL_MS = 60_000;
