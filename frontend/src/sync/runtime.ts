import { Effect, Exit, Layer, ManagedRuntime } from "effect";
import type { GithubCardScope } from "../api/cards-endpoints.ts";
import { ApiClient, ApiConfig, endpointUrl } from "../api/client.ts";
import {
  drivePickerConfig,
  driveRecipients,
  searchDriveFiles,
  shareDriveFile,
} from "../api/drive-endpoints.ts";
import { browseChannels, type ChannelFilter } from "../api/endpoints.ts";
import type { EventPrefill, EventSection } from "../api/event-endpoints.ts";
import type { FizzyMessageScope } from "../api/fizzy-endpoints.ts";
import { prepareGooglePicker } from "../api/google-picker.ts";
import { type ForwardSearch, readMessage } from "../api/message-endpoints.ts";
import * as swarmApi from "../api/swarm-endpoints.ts";
import { welcome as readWelcome } from "../api/welcome-endpoints.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ActivityState } from "../gen/ActivityState.ts";
import type { ActivityTab } from "../gen/ActivityTab.ts";
import type { AgentApproval } from "../gen/AgentApproval.ts";
import type { AnnouncementFollows } from "../gen/AnnouncementFollows.ts";
import type { ApprovalDecision } from "../gen/ApprovalDecision.ts";
import type { AttendanceResponse } from "../gen/AttendanceResponse.ts";
import type { BoardAutomations } from "../gen/BoardAutomations.ts";
import type { BoardPostForm } from "../gen/BoardPostForm.ts";
import type { BoardTagCatalog } from "../gen/BoardTagCatalog.ts";
import type { CancelEvent } from "../gen/CancelEvent.ts";
import type { ChannelDirectory } from "../gen/ChannelDirectory.ts";
import type { ChannelWebhook } from "../gen/ChannelWebhook.ts";
import type { ChannelWebhookCredential } from "../gen/ChannelWebhookCredential.ts";
import type { ChannelWebhookList } from "../gen/ChannelWebhookList.ts";
import type { CreateBoardTagRule } from "../gen/CreateBoardTagRule.ts";
import type { CreateChannelWebhook } from "../gen/CreateChannelWebhook.ts";
import type { CreatedFizzyCard } from "../gen/CreatedFizzyCard.ts";
import type { CreateEvent } from "../gen/CreateEvent.ts";
import type { CreateFizzyCard } from "../gen/CreateFizzyCard.ts";
import type { CreatePoll } from "../gen/CreatePoll.ts";
import type { CreateRoom } from "../gen/CreateRoom.ts";
import type { CreateScheduledMessage } from "../gen/CreateScheduledMessage.ts";
import type { CreateSwarmTask } from "../gen/CreateSwarmTask.ts";
import type { CreateUpload } from "../gen/CreateUpload.ts";
import type { CreateWorkHandoff } from "../gen/CreateWorkHandoff.ts";
import type { CreateWorkLink } from "../gen/CreateWorkLink.ts";
import type { DirectUpload } from "../gen/DirectUpload.ts";
import type { DriveFileList } from "../gen/DriveFileList.ts";
import type { DriveRecipientList } from "../gen/DriveRecipientList.ts";
import type { DriveShare } from "../gen/DriveShare.ts";
import type { EventAttendance } from "../gen/EventAttendance.ts";
import type { EventDetail } from "../gen/EventDetail.ts";
import type { EventForm } from "../gen/EventForm.ts";
import type { EventList } from "../gen/EventList.ts";
import type { FizzyMessageCardForm } from "../gen/FizzyMessageCardForm.ts";
import type { ForwardDestinationList } from "../gen/ForwardDestinationList.ts";
import type { ForwardTarget } from "../gen/ForwardTarget.ts";
import type { GithubDiscussion } from "../gen/GithubDiscussion.ts";
import type { GithubPullRequestActions } from "../gen/GithubPullRequestActions.ts";
import type { GithubReviewKind } from "../gen/GithubReviewKind.ts";
import type { GithubSubscription } from "../gen/GithubSubscription.ts";
import type { GithubSubscriptionList } from "../gen/GithubSubscriptionList.ts";
import type { GithubWriteResult } from "../gen/GithubWriteResult.ts";
import type { Icon } from "../gen/Icon.ts";
import type { InboundEmail } from "../gen/InboundEmail.ts";
import type { Involvement } from "../gen/Involvement.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { MessagePage } from "../gen/MessagePage.ts";
import type { MessageRead } from "../gen/MessageRead.ts";
import type { PinList } from "../gen/PinList.ts";
import type { Room } from "../gen/Room.ts";
import type { RoomCategory } from "../gen/RoomCategory.ts";
import type { RoomForm } from "../gen/RoomForm.ts";
import type { RoomKind } from "../gen/RoomKind.ts";
import type { RoomLeft } from "../gen/RoomLeft.ts";
import type { RoomMutation } from "../gen/RoomMutation.ts";
import type { RoomRemoved } from "../gen/RoomRemoved.ts";
import type { SaveBoardTag } from "../gen/SaveBoardTag.ts";
import type { SavedFilter } from "../gen/SavedFilter.ts";
import type { SavedItem } from "../gen/SavedItem.ts";
import type { SavedStatus } from "../gen/SavedStatus.ts";
import type { ScheduledMessage } from "../gen/ScheduledMessage.ts";
import type { SubscribeGithubRepository } from "../gen/SubscribeGithubRepository.ts";
import type { SudoSubmission } from "../gen/SudoSubmission.ts";
import type { SwarmBudgetInput } from "../gen/SwarmBudgetInput.ts";
import type { ThreadAccessMembers } from "../gen/ThreadAccessMembers.ts";
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import type { ThreadFilter } from "../gen/ThreadFilter.ts";
import type { ThreadInvolvement } from "../gen/ThreadInvolvement.ts";
import type { ThreadVisibility } from "../gen/ThreadVisibility.ts";
import type { UpdateBoardSlaTimers } from "../gen/UpdateBoardSlaTimers.ts";
import type { UpdateBoardTagPolicy } from "../gen/UpdateBoardTagPolicy.ts";
import type { UpdateChannelWebhook } from "../gen/UpdateChannelWebhook.ts";
import type { UpdateEvent } from "../gen/UpdateEvent.ts";
import type { UpdateGithubSubscription } from "../gen/UpdateGithubSubscription.ts";
import type { UpdateRoom } from "../gen/UpdateRoom.ts";
import type { UpdateScheduledMessage } from "../gen/UpdateScheduledMessage.ts";
import type { UpdateThread } from "../gen/UpdateThread.ts";
import type { UpdateWork } from "../gen/UpdateWork.ts";
import type { WorkFilter } from "../gen/WorkFilter.ts";
import type { WorkLinkForm } from "../gen/WorkLinkForm.ts";
import type { WorkspaceCategory } from "../gen/WorkspaceCategory.ts";
import type { WorkspaceWelcome } from "../gen/WorkspaceWelcome.ts";
import type { WorkStatus } from "../gen/WorkStatus.ts";
import type { ActivityAction } from "../store/activity.ts";
import type { ApprovalFilter } from "../store/approvals.ts";
import type { BoardQuery } from "../store/boards.ts";
import type { LedgerFilter } from "../store/ledger.ts";
import type { RoomSlot } from "../store/organize.ts";
import type { ScheduledListKey } from "../store/scheduled.ts";
import { store } from "../store/store.ts";
import * as activityActions from "./activity-actions.ts";
import * as agentActions from "./agent-actions.ts";
import * as announcementActions from "./announcement-actions.ts";
import * as approvalActions from "./approval-actions.ts";
import * as boardActions from "./board-actions.ts";
import * as cardActions from "./card-actions.ts";
import { listenForChatSounds, playChatSound } from "./chat-sounds.ts";
import { Engine } from "./engine.ts";
import * as eventActions from "./event-actions.ts";
import * as fizzyActions from "./fizzy-actions.ts";
import { SyncServices } from "./layers.ts";
import * as ledgerActions from "./ledger-actions.ts";
import { Lifecycle } from "./lifecycle.ts";
import * as messageActions from "./message-actions.ts";
import { followMessageChimes, holdChimeView } from "./message-chime.ts";
import * as messageViewActions from "./message-view-actions.ts";
import * as organizeActions from "./organize-actions.ts";
import { Outbox, type SendOptions } from "./outbox.ts";
import { Presence } from "./presence.ts";
import { keepPushSubscriptionFresh } from "./push-enrollment.ts";
import * as confirmationActions from "./reauthentication.ts";
import * as roomActions from "./room-actions.ts";
import { ActionError, type ActionFailure, asAction } from "./run.ts";
import * as savedActions from "./saved-actions.ts";
import * as scheduledActions from "./scheduled-actions.ts";
import * as searchActions from "./search-actions.ts";
import * as session from "./session.ts";
import { reloadForNewSignIn } from "./sign-in-change.ts";
import { onResync, onSyncEvents } from "./signals.ts";
import { SyncSocket } from "./socket.ts";
import * as threadActions from "./thread-actions.ts";
import { prefetchMemberships } from "./thread-prefetch.ts";
import { Typing } from "./typing.ts";
import * as workActions from "./work-actions.ts";
import * as workspaceLayoutActions from "./workspace-layout-actions.ts";

export type {
  ConfirmationPrompt,
  GoogleReturn,
  GoogleStart,
  Submitted,
  SudoHere,
  SudoStatus,
} from "./reauthentication.ts";

export { afterConfirming, spaReturnPath } from "./reauthentication.ts";

export type { ChannelFilter, EventPrefill, EventSection, GithubCardScope };

export { withMoreEvents } from "./event-actions.ts";

export { withMoreLinkEvents } from "./work-actions.ts";

const API_BASE = "/api/v1";

/**
 * The app's one confirmation: writes held for a fresh confirmation wait on its dialog. A Google
 * round trip's writes are bound to the person signed in.
 */
export const confirmationGate = confirmationActions.makeConfirmationGate({
  viewer: () => store.getState().me?.user.id ?? store.getState().boot?.user.id ?? null,
});

/**
 * The one Effect runtime the app shares. Code outside src/api and src/sync never imports
 * `effect`: it calls `actions`, plain async functions that run Effect programs here. Building it
 * opens nothing; the socket connects when `actions.start()` starts the engine.
 */
export const runtime = ManagedRuntime.make(
  SyncServices.pipe(
    Layer.provideMerge(
      Layer.mergeAll(
        ApiConfig.layer(API_BASE),
        ApiClient.layerBrowser(API_BASE).pipe(Layer.provide(confirmationGate.layer)),
        SyncSocket.layerWebSocket,
        Lifecycle.layerBrowser,
      ),
    ),
  ),
);

const runEngine = Engine.use((engine) => engine.run);

let started: Promise<void> | null = null;

/** Reads `Presence` synchronously, without building the runtime from a render; `null` before. */
const withBuiltPresence = <A>(read: (presence: Presence["Service"]) => A) =>
  runtime.cachedContext === undefined
    ? null
    : runtime.runSyncExit(Presence.use((presence) => Effect.sync(() => read(presence))));

/** An `actions.onActive` listener, and how to stop it once `Presence` holds it. */
interface ActiveRegistration {
  readonly listener: () => void;
  stop: (() => void) | null;
}

/**
 * `onActive` listeners registered before the runtime existed. A room opened on a cold load
 * subscribes from its effect before the shell's starts the engine; they join `Presence` before
 * anything can tell them the tab is in use.
 */
const queuedActiveListeners = new Set<ActiveRegistration>();

/** Hands the queued `onActive` listeners to `presence`. */
const attachQueuedActiveListeners = (presence: Presence["Service"]) => {
  for (const registration of queuedActiveListeners) {
    registration.stop = presence.onActive(registration.listener);
  }

  queuedActiveListeners.clear();
};

type AppServices = ManagedRuntime.ManagedRuntime.Services<typeof runtime>;

/** Runs an action; failures reject with an `ActionError` whose message is fit to show. */
export const runAction = <A, E extends ActionFailure>(
  effect: Effect.Effect<A, E, AppServices>,
  signal?: AbortSignal,
): Promise<A> => runtime.runPromise(asAction(effect), { signal });

/** Message actions (S2). Each lands the server's reply in the store; failures reject. */
const messages = {
  /** Reads one reachable message without opening or caching its conversation. */
  read: (messageId: number): Promise<MessageRead> => runAction(readMessage(messageId)),
  edit: (messageId: number, body: Parameters<typeof messageActions.edit>[1]): Promise<MessageDTO> =>
    runAction(messageActions.edit(messageId, body)),
  source: (messageId: number): Promise<string> => runAction(messageActions.source(messageId)),
  remove: (messageId: number): Promise<void> => runAction(messageActions.remove(messageId)),
  toggleReaction: (
    messageId: number,
    content: string,
    shown: { readonly title: string; readonly imageUrl: string | null },
  ): Promise<void> => runAction(messageActions.toggleReaction(messageId, content, shown)),
  boost: (messageId: number, text: string): Promise<void> =>
    runAction(messageActions.boost(messageId, text)),
  removeBoost: (messageId: number, boostId: number): Promise<void> =>
    runAction(messageActions.removeBoost(messageId, boostId)),
  setPinned: (messageId: number, pinned: boolean): Promise<void> =>
    runAction(messageActions.setPinned(messageId, pinned)),
  pins: (roomId: number): Promise<PinList> => runAction(messageActions.pins(roomId)),
  save: (messageId: number, remindAt: string | null = null): Promise<SavedItem> =>
    runAction(messageActions.save(messageId, remindAt)),
  unsave: (messageId: number): Promise<void> => runAction(messageActions.unsave(messageId)),
  /** Rooms and threads to forward to; `search` narrows them, or asks for more of one room. */
  forwardDestinations: (search: ForwardSearch = {}): Promise<ForwardDestinationList> =>
    runAction(messageActions.forwardDestinations(search)),
  forward: (
    messageId: number,
    note: string | null,
    destinations: readonly ForwardTarget[],
  ): Promise<readonly MessageDTO[]> =>
    runAction(messageActions.forward(messageId, note, destinations)),
  startUpload: (body: CreateUpload): Promise<DirectUpload> =>
    runAction(messageActions.startUpload(body)),
  /**
   * "Mark unread from here": the divider moves and the sidebar counts from it. Answers the first
   * unread message's id.
   */
  markUnreadFrom: (roomId: number, messageId: number): Promise<number | null> =>
    runAction(messageViewActions.markUnreadFrom(roomId, messageId)),
  /** Every brand and workspace icon, for the emoji picker's Custom tab. */
  customIcons: (): Promise<readonly Icon[]> => runAction(messageViewActions.customIcons()),
};

/** Thread actions (S2). Loads land in the store (errors too); writes reject on failure. */
const threads = {
  /** Subscribes and loads the pane: the newest replies, or those around `focusMessageId`. */
  open: (threadId: number, focusMessageId: number | null = null): Promise<void> =>
    runAction(threadActions.open(threadId, focusMessageId)),
  /** Loads the open pane again (its Retry); doesn't subscribe a second time. */
  reload: (threadId: number, focusMessageId: number | null = null): Promise<void> =>
    runAction(threadActions.reload(threadId, focusMessageId)),
  close(threadId: number): void {
    runtime.runFork(threadActions.close(threadId));
  },
  /** The room a thread lives in (a bare thread link's resolver). */
  locate: (threadId: number): Promise<number> => runAction(threadActions.locate(threadId)),
  /** The thread's detail, for a resolver that needs its work and permissions. */
  read: (threadId: number): Promise<ThreadDetail> => runAction(threadActions.read(threadId)),
  loadOlder: (threadId: number): Promise<void> => runAction(threadActions.loadOlder(threadId)),
  loadNewer: (threadId: number): Promise<void> => runAction(threadActions.loadNewer(threadId)),
  create: (
    roomId: number,
    parentMessageId: number,
    markdown: string,
    options?: {
      readonly name?: string | null;
      readonly attachmentSignedId?: string | null;
      readonly attachmentSignedIds?: readonly string[];
      readonly attachmentSpoilers?: readonly boolean[];
      readonly clientMessageId?: string;
      readonly driveFileIds?: readonly string[];
      readonly gifSlug?: string | undefined;
      readonly stickerId?: number | null;
      readonly visibility?: ThreadVisibility;
    },
  ): Promise<number> => runAction(threadActions.create(roomId, parentMessageId, markdown, options)),
  update: (threadId: number, body: UpdateThread): Promise<void> =>
    runAction(threadActions.update(threadId, body)),
  /** Deletes the thread (a moderator's; a board post's "Delete post"). */
  remove: (threadId: number): Promise<void> => runAction(threadActions.remove(threadId)),
  follow: (threadId: number, involvement: ThreadInvolvement | null): Promise<void> =>
    runAction(threadActions.follow(threadId, involvement)),
  markRead: (threadId: number): Promise<void> => runAction(threadActions.markRead(threadId)),
  list: (roomId: number, filter: ThreadFilter): Promise<void> =>
    runAction(threadActions.list(roomId, filter)),
  /** The next page of the list the Threads pane shows. */
  loadMoreThreads: (roomId: number): Promise<void> =>
    runAction(threadActions.loadMoreThreads(roomId)),
  /** The viewer's memberships in the room's active threads, so reply indicators can show unread. */
  prefetchMemberships: (roomId: number): Promise<void> => runAction(prefetchMemberships(roomId)),
  /** Who a private thread is shared with (access, not following). */
  accessMembers: (threadId: number): Promise<ThreadAccessMembers> =>
    runAction(threadActions.accessMembers(threadId)),
  /** Shares a private thread with someone in its room. */
  invite: (threadId: number, userId: number): Promise<ThreadAccessMembers> =>
    runAction(threadActions.invite(threadId, userId)),
  /** Removes someone from a private thread; the viewer's own id leaves it. */
  removeMember: (threadId: number, userId: number): Promise<void> =>
    runAction(threadActions.removeMember(threadId, userId)),
};

/**
 * The activity inbox (S3). Loads land in the store (a failure as the list's `error`) and never
 * reject; state changes show at once and reject (rolled back) on failure.
 */
const activity = {
  /** Loads (or reloads) a tab's first page in one state. */
  load: (tab: ActivityTab, status: ActivityState): Promise<void> =>
    runAction(activityActions.load(tab, status)),
  /** Loads the tab's next page in that state, if any. */
  loadMore: (tab: ActivityTab, status: ActivityState): Promise<void> =>
    runAction(activityActions.loadMore(tab, status)),
  /** Refreshes the badge; answers the count. */
  loadUnreadCount: (): Promise<number> => runAction(activityActions.loadUnreadCount()),
  /** Read, unread, handled, or unhandled ("Clear handled"). */
  setState: (activityItemId: number, action: ActivityAction): Promise<ActivityItem> =>
    runAction(activityActions.setState(activityItemId, action)),
  /** Marks it read and answers it; then go to `activityDestination(item)`. */
  open: (activityItemId: number): Promise<ActivityItem> =>
    runAction(activityActions.open(activityItemId)),
  /** Marks every accessible unread activity item read; answers the new unread count. */
  markAllRead: (): Promise<number> => runAction(activityActions.markAllRead()),
};

/** The Saved page (S3). Loads never reject; writes show at once and reject on failure. */
const saved = {
  load: (filter: SavedFilter): Promise<void> => runAction(savedActions.load(filter)),
  loadMore: (filter: SavedFilter): Promise<void> => runAction(savedActions.loadMore(filter)),
  /** Mark done (`done`) or reopen (`in_progress`). */
  setStatus: (savedItemId: number, status: SavedStatus): Promise<SavedItem> =>
    runAction(savedActions.setStatus(savedItemId, status)),
  /** Unsave. */
  remove: (savedItemId: number): Promise<void> => runAction(savedActions.remove(savedItemId)),
  /** Undoes a removal: saves the message again with its status and (still due) reminder. */
  restore: (removed: SavedItem): Promise<SavedItem> => runAction(savedActions.restore(removed)),
  /** Sets (RFC 3339, future) or clears (`null`) the reminder; saves the message if it wasn't. */
  setReminder: (messageId: number, remindAt: string | null): Promise<SavedItem> =>
    runAction(savedActions.setReminder(messageId, remindAt)),
};

/** Scheduled messages (S3, and the composer's). Loads never reject; writes reject on failure. */
const scheduled = {
  replyPage: (
    roomId: number,
    threadId: number | null,
    before: number | null,
  ): Promise<MessagePage> =>
    runAction(scheduledActions.replyPage(roomId, threadId, before === null ? null : { before })),
  /** Loads (or reloads) `pending`, `past` or `room:<id>` (see `roomScheduledKey`). */
  load: (key: ScheduledListKey): Promise<void> => runAction(scheduledActions.load(key)),
  loadMore: (key: ScheduledListKey): Promise<void> => runAction(scheduledActions.loadMore(key)),
  create: (roomId: number, body: CreateScheduledMessage): Promise<ScheduledMessage> =>
    runAction(scheduledActions.create(roomId, body)),
  /** New text and/or time. */
  update: (id: number, body: UpdateScheduledMessage): Promise<ScheduledMessage> =>
    runAction(scheduledActions.update(id, body)),
  /**
   * `"sent"`, or `"held"` (202: it stays scheduled). Rejects when it was dropped instead, with an
   * error `isScheduledDropped` recognises (its message is the reason).
   */
  sendNow: (id: number): Promise<"sent" | "held"> => runAction(scheduledActions.sendNow(id)),
  /** Cancels it at once; it comes back if refused (409 while sending). */
  cancel: (id: number): Promise<void> => runAction(scheduledActions.cancel(id)),
};

/** The agent screens (S4). Loads land in the store (failures as its error) and never reject. */
const agents = {
  /** Loads (or reloads) the directory. */
  loadDirectory: (): Promise<void> => runAction(agentActions.loadDirectory()),
  /** Loads (or reloads) an agent's profile. */
  loadProfile: (agentId: number): Promise<void> => runAction(agentActions.loadProfile(agentId)),
};

/**
 * Agents' approval requests (S4). Loads never reject; a decision shows at once and rejects (put
 * back) when the server refuses it.
 */
const approvals = {
  /** Loads (or reloads) an agent's first page in `filter`. */
  load: (agentId: number, filter: ApprovalFilter): Promise<void> =>
    runAction(approvalActions.load(agentId, filter)),
  loadMore: (agentId: number, filter: ApprovalFilter): Promise<void> =>
    runAction(approvalActions.loadMore(agentId, filter)),
  /** Approves or denies, with an optional note; answers the server's copy. */
  decide: (id: number, decision: ApprovalDecision, note: string | null): Promise<AgentApproval> =>
    runAction(approvalActions.decide(id, decision, note)),
};

/** Agents' event ledgers (S4). Loads land in the store (a 403 too) and never reject. */
const ledger = {
  /** Loads (or reloads) an agent's first page in `filter`. */
  load: (agentId: number, filter: LedgerFilter): Promise<void> =>
    runAction(ledgerActions.load(agentId, filter)),
  loadMore: (agentId: number, filter: LedgerFilter): Promise<void> =>
    runAction(ledgerActions.loadMore(agentId, filter)),
};

/** True for `actions.scheduled.sendNow`'s rejection when the message was dropped, not sent. */
export function isScheduledDropped(error: Error): boolean {
  return error instanceof ActionError && error.tag === "ScheduledDropped";
}

/**
 * Whether a work URL from the server (a link, the run) is safe in an `href`: `https://` or
 * site-relative. The decoder drops the rest already; components check again.
 */
export { isSafeWorkHref } from "../lib/work-href.ts";

/** Work tracking (S4). Loads and refreshes never reject; writes reject on failure. */
const work = {
  update: (threadId: number, body: UpdateWork): Promise<void> =>
    runAction(boardActions.update(threadId, body)),
  handoff: (threadId: number, body: CreateWorkHandoff): Promise<void> =>
    runAction(boardActions.handoff(threadId, body)),
  /** The events a post can link to: the pages that hold the first `rows`, and one at least. */
  linkForm: (threadId: number, rows: number): Promise<WorkLinkForm> =>
    runAction(workActions.linkForm(threadId, rows)),
  moreLinkEvents: (threadId: number, before: string): Promise<WorkLinkForm> =>
    runAction(workActions.moreLinkEvents(threadId, before)),
  addLink: (threadId: number, input: CreateWorkLink): Promise<ThreadDetail> =>
    runAction(workActions.addLink(threadId, input)),
  removeLink: (threadId: number, linkId: number): Promise<ThreadDetail> =>
    runAction(workActions.removeLink(threadId, linkId)),
  /** Loads (or reloads) a filter of the work list. */
  loadList: (filter: WorkFilter): Promise<void> => runAction(workActions.loadList(filter)),
  /** Loads the next page of a filter of the work list. */
  loadMore: (filter: WorkFilter): Promise<void> => runAction(workActions.loadMore(filter)),
  /** Refetches a thread's detail after live work facts moved past the pane's. */
  refresh: (threadId: number): Promise<void> => runAction(workActions.refresh(threadId)),
  /** Moves, starts (on an untracked thread) or stops (`null`) tracking; optimistic. */
  setStatus: (threadId: number, status: WorkStatus | null): Promise<ThreadDetail> =>
    runAction(workActions.setStatus(threadId, status)),
  /** Assigns (or, with `null`, unassigns) the owner; optimistic. */
  assign: (threadId: number, ownerId: number | null): Promise<ThreadDetail> =>
    runAction(workActions.assign(threadId, ownerId)),
  /** Records the result, or clears it (`null`). */
  saveResult: (threadId: number, markdown: string | null): Promise<ThreadDetail> =>
    runAction(workActions.saveResult(threadId, markdown)),
  /** Hands the work to an agent from `handoffReceivers`. */
  handOff: (threadId: number, body: CreateWorkHandoff): Promise<ThreadDetail> =>
    runAction(workActions.handOff(threadId, body)),
};

/**
 * Global search (S3). Loads land in the search store (errors too) and never reject; writes to
 * the recent searches reject on failure, after putting the list back.
 */
const search = {
  /** Loads the query's first page (sections included); a held list keeps its rows meanwhile. */
  run: (query: string): Promise<void> => runAction(searchActions.run(query)),
  /** The next older page of the query's matches. */
  loadMore: (query: string): Promise<void> => runAction(searchActions.loadMore(query)),
  loadRecents: (): Promise<void> => runAction(searchActions.loadRecents()),
  /** Remembers a submitted query (it moves to the top of the recents at once). */
  record: (query: string): Promise<void> => runAction(searchActions.record(query)),
  /** Forgets every recent search. */
  clearRecents: (): Promise<void> => runAction(searchActions.clearRecents()),
};

/**
 * Sidebar organisation (S3). Each change shows at once and rolls back if the server refuses;
 * failures reject with an `ActionError` (a stale category order's is tagged `Conflict`, and the
 * sidebar has been fetched again by then).
 */
const organize = {
  moveRoom: (roomId: number, slot: RoomSlot): Promise<void> =>
    runAction(organizeActions.moveRoom(roomId, slot)),
  favorite: (roomId: number, index?: number): Promise<void> =>
    runAction(organizeActions.favorite(roomId, index)),
  unfavorite: (roomId: number): Promise<void> => runAction(organizeActions.unfavorite(roomId)),
  createCategory: (name: string, roomId: number | null = null): Promise<RoomCategory> =>
    runAction(organizeActions.createCategory(name, roomId)),
  renameCategory: (categoryId: number, name: string): Promise<void> =>
    runAction(organizeActions.renameCategory(categoryId, name)),
  setCollapsed: (categoryId: number, collapsed: boolean): Promise<void> =>
    runAction(organizeActions.setCollapsed(categoryId, collapsed)),
  deleteCategory: (categoryId: number): Promise<void> =>
    runAction(organizeActions.deleteCategory(categoryId)),
  reorderCategories: (categoryIds: readonly number[]): Promise<void> =>
    runAction(organizeActions.reorderCategories(categoryIds)),
  setInvolvement: (roomId: number, involvement: Involvement): Promise<void> =>
    runAction(organizeActions.setInvolvement(roomId, involvement)),
};

/**
 * The shared workspace layout (C3, C14), for administrators: each change shows at once and rolls
 * back if the server refuses; failures reject with an `ActionError` (a stale category order's is
 * tagged `Conflict`, and the sidebar has been fetched again by then).
 */
const workspaceLayout = {
  moveRoom: (
    roomId: number,
    categoryId: number | null,
    beforeRoomId: number | null,
  ): Promise<void> => runAction(workspaceLayoutActions.moveRoom(roomId, categoryId, beforeRoomId)),
  createCategory: (name: string): Promise<WorkspaceCategory> =>
    runAction(workspaceLayoutActions.createCategory(name)),
  renameCategory: (categoryId: number, name: string): Promise<void> =>
    runAction(workspaceLayoutActions.renameCategory(categoryId, name)),
  deleteCategory: (categoryId: number): Promise<void> =>
    runAction(workspaceLayoutActions.deleteCategory(categoryId)),
  reorderCategories: (categoryIds: readonly number[]): Promise<void> =>
    runAction(workspaceLayoutActions.reorderCategories(categoryIds)),
};

/** Room management plumbing; readable form facts and successful writes land before resolving. */
const rooms = {
  newForm: (type: RoomKind): Promise<RoomForm> => runAction(roomActions.newForm(type)),
  editForm: (roomId: number): Promise<RoomForm> => runAction(roomActions.editForm(roomId)),
  create: (body: CreateRoom): Promise<RoomMutation> => runAction(roomActions.create(body)),
  update: (roomId: number, body: UpdateRoom): Promise<RoomMutation> =>
    runAction(roomActions.update(roomId, body)),
  remove: (roomId: number): Promise<RoomRemoved> => runAction(roomActions.remove(roomId)),
  leave: (roomId: number): Promise<RoomLeft> => runAction(roomActions.leave(roomId)),
  /** `leave`, for a group DM. */
  leaveDirect: (roomId: number): Promise<RoomLeft> => rooms.leave(roomId),
  githubSubscriptions: (roomId: number): Promise<GithubSubscriptionList> =>
    runAction(roomActions.githubSubscriptions(roomId)),
  subscribeRepository: (
    roomId: number,
    body: SubscribeGithubRepository,
  ): Promise<GithubSubscription> => runAction(roomActions.subscribeRepository(roomId, body)),
  updateGithubSubscription: (
    roomId: number,
    subscriptionId: number,
    body: UpdateGithubSubscription,
  ): Promise<GithubSubscription> =>
    runAction(roomActions.updateGithubSubscription(roomId, subscriptionId, body)),
  unsubscribeRepository: (roomId: number, subscriptionId: number): Promise<GithubSubscription> =>
    runAction(roomActions.unsubscribeRepository(roomId, subscriptionId)),
  inboundEmail: (roomId: number): Promise<InboundEmail> =>
    runAction(roomActions.inboundEmail(roomId)),
  rotateInboundEmail: (roomId: number): Promise<InboundEmail> =>
    runAction(roomActions.rotateInboundEmail(roomId)),
  channelWebhooks: (roomId: number): Promise<ChannelWebhookList> =>
    runAction(roomActions.channelWebhooks(roomId)),
  /** The credential is for one-time display; callers must not keep it anywhere lasting. */
  createChannelWebhook: (
    roomId: number,
    body: CreateChannelWebhook,
  ): Promise<ChannelWebhookCredential> => runAction(roomActions.createChannelWebhook(roomId, body)),
  updateChannelWebhook: (
    roomId: number,
    webhookId: number,
    body: UpdateChannelWebhook,
  ): Promise<ChannelWebhook> =>
    runAction(roomActions.updateChannelWebhook(roomId, webhookId, body)),
  deleteChannelWebhook: (roomId: number, webhookId: number): Promise<void> =>
    runAction(roomActions.deleteChannelWebhook(roomId, webhookId)),
  regenerateChannelWebhook: (
    roomId: number,
    webhookId: number,
  ): Promise<ChannelWebhookCredential> =>
    runAction(roomActions.regenerateChannelWebhook(roomId, webhookId)),
  /** The test message arrives in the room over sync like any other post. */
  testChannelWebhook: (roomId: number, webhookId: number): Promise<void> =>
    runAction(roomActions.testChannelWebhook(roomId, webhookId)).then(() => undefined),
};

/**
 * Announcement rooms: the room's flag, publishing a message, and the follows that copy published
 * messages into other rooms. Failures reject with an `ActionError`.
 */
const announcements = {
  set: (roomId: number, announcement: boolean): Promise<Room> =>
    runAction(announcementActions.setAnnouncement(roomId, announcement)),
  /** Publishing again answers the message as it is; it never sends a second copy. */
  publish: (messageId: number): Promise<MessageDTO> =>
    runAction(announcementActions.publish(messageId)),
  follows: (roomId: number): Promise<AnnouncementFollows> =>
    runAction(announcementActions.follows(roomId)),
  follow: (sourceRoomId: number, targetRoomId: number): Promise<AnnouncementFollows> =>
    runAction(announcementActions.follow(sourceRoomId, targetRoomId)),
  unfollow: (sourceRoomId: number, targetRoomId: number): Promise<void> =>
    runAction(announcementActions.unfollow(sourceRoomId, targetRoomId)),
};

/** Card actions (S3): polls, events and previews. Loads land in the store; writes reject. */
const cards = {
  fizzyForm: (scope: FizzyMessageScope): Promise<FizzyMessageCardForm> =>
    runAction(fizzyActions.form(scope)),
  createFizzy: (scope: FizzyMessageScope, body: CreateFizzyCard): Promise<CreatedFizzyCard> =>
    runAction(fizzyActions.create(scope, body)),
  /** The viewer's results for a poll (an anonymous poll's own choice comes only from here). */
  loadPoll: (roomId: number, pollId: number): Promise<void> =>
    runAction(cardActions.loadPoll(roomId, pollId)),
  /** Sends the viewer's whole ballot (`[]` takes it back); shown at once, put back if refused. */
  vote: (roomId: number, pollId: number, optionIds: readonly number[]): Promise<void> =>
    runAction(cardActions.vote(roomId, pollId, optionIds)),
  endPoll: (roomId: number, pollId: number): Promise<void> =>
    runAction(cardActions.endPoll(roomId, pollId)),
  /** Posts a question with its poll; a retry with the same `clientMessageId` posts nothing new. */
  createPoll: (roomId: number, body: CreatePoll): Promise<MessageDTO> =>
    runAction(cardActions.createPoll(roomId, body)),
  loadAttendance: (roomId: number, eventId: number): Promise<void> =>
    runAction(cardActions.loadAttendance(roomId, eventId)),
  /** Answers an event; shown at once, put back if refused. */
  respond: (
    roomId: number,
    eventId: number,
    response: AttendanceResponse,
    applyToFuture: boolean,
  ): Promise<void> => runAction(cardActions.respond(roomId, eventId, response, applyToFuture)),
  loadGithub: (roomId: number, pullRequestId: number, scope: GithubCardScope): Promise<void> =>
    runAction(cardActions.loadGithub(roomId, pullRequestId, scope)),
  /** What this viewer can post. The card shows a control only when its flag is set. */
  githubActions: (roomId: number, pullRequestId: number): Promise<GithubPullRequestActions> =>
    runAction(cardActions.githubActions(roomId, pullRequestId)),
  /**
   * One shared `/actions` read for this room and pull request. `reason` names the completed
   * preview load (and a retry); a read already in flight for that reason is joined.
   */
  loadGithubActions: (roomId: number, pullRequestId: number, reason: string): Promise<void> =>
    runAction(cardActions.loadGithubActions(roomId, pullRequestId, reason)),
  /** Classic Discuss: the mapping row, then the card reloads so `/actions` can answer. */
  discussGithub: (
    roomId: number,
    pullRequestId: number,
    messageId: number,
  ): Promise<GithubDiscussion> =>
    runAction(cardActions.discussGithub(roomId, pullRequestId, messageId)),
  /** Posts an issue comment as the viewer; the card refetches when it lands. */
  commentOnGithub: (
    roomId: number,
    pullRequestId: number,
    scope: GithubCardScope,
    body: string,
  ): Promise<GithubWriteResult> =>
    runAction(cardActions.commentOnGithub(roomId, pullRequestId, scope, body)),
  /** Approves, requests changes, or leaves a review comment; the card refetches when it lands. */
  reviewGithub: (
    roomId: number,
    pullRequestId: number,
    scope: GithubCardScope,
    event: GithubReviewKind,
    body: string,
  ): Promise<GithubWriteResult> =>
    runAction(cardActions.reviewGithub(roomId, pullRequestId, scope, event, body)),
  /** Asks those GitHub usernames to review; the card refetches when it lands. */
  requestGithubReviewers: (
    roomId: number,
    pullRequestId: number,
    scope: GithubCardScope,
    reviewers: string,
  ): Promise<GithubWriteResult> =>
    runAction(cardActions.requestGithubReviewers(roomId, pullRequestId, scope, reviewers)),
  loadFizzy: (roomId: number, fizzyCardId: number, messageId: number): Promise<void> =>
    runAction(cardActions.loadFizzy(roomId, fizzyCardId, messageId)),
  loadQuote: (roomId: number, referenceId: number): Promise<void> =>
    runAction(cardActions.loadQuote(roomId, referenceId)),
};

/** Calendar reads and writes return current facts; failures reject with field-aware ActionError. */
const events = {
  /** The room's events: of each section, the pages that hold its first `rows`, and one at least. */
  list: (roomId: number, rows: Readonly<Record<EventSection, number>>): Promise<EventList> =>
    runAction(eventActions.list(roomId, rows)),
  /** A section's page after `before`, for `withMoreEvents`. */
  more: (roomId: number, section: EventSection, before: string): Promise<EventList> =>
    runAction(eventActions.more(roomId, section, before)),
  /** The new-event form, with a prefilled link's values if any. */
  newForm: (roomId: number, prefill: EventPrefill | null = null): Promise<EventForm> =>
    runAction(eventActions.newForm(roomId, prefill)),
  read: (roomId: number, eventId: number): Promise<EventDetail> =>
    runAction(eventActions.read(roomId, eventId)),
  editForm: (roomId: number, eventId: number): Promise<EventForm> =>
    runAction(eventActions.editForm(roomId, eventId)),
  create: (roomId: number, body: CreateEvent): Promise<EventDetail> =>
    runAction(eventActions.create(roomId, body)),
  update: (roomId: number, eventId: number, body: UpdateEvent): Promise<EventDetail> =>
    runAction(eventActions.update(roomId, eventId, body)),
  cancel: (roomId: number, eventId: number, body: CancelEvent): Promise<EventDetail> =>
    runAction(eventActions.cancel(roomId, eventId, body)),
  attendance: (roomId: number, eventId: number): Promise<EventAttendance> =>
    runAction(eventActions.attendance(roomId, eventId)),
  respond: (
    roomId: number,
    eventId: number,
    response: AttendanceResponse,
    applyToFuture = false,
  ): Promise<EventDetail> =>
    runAction(eventActions.respond(roomId, eventId, response, applyToFuture)),
  /**
   * Calls `onChange` after each applied batch that changes an event in `roomId` (see
   * `changesRoomEvents`), and whenever the room's topic is resynced (its events since the last
   * one were lost, so any of them might have changed the calendar), holding the room's topic
   * meanwhile, so an open calendar screen can read itself again. Returns the stop.
   */
  watch(roomId: number, onChange: () => void): () => void {
    runtime.runFork(eventActions.holdRoom(roomId));

    const stopEvents = onSyncEvents((applied) => {
      if (applied.some((event) => eventActions.changesRoomEvents(event, roomId))) {
        onChange();
      }
    });

    const stopResyncs = onResync((topics) => {
      if (eventActions.resyncsRoom(topics, roomId)) {
        onChange();
      }
    });

    return () => {
      stopEvents();
      stopResyncs();
      runtime.runFork(eventActions.releaseRoom(roomId));
    };
  },
};

/** What React calls. Nothing here throws synchronously; failures land in the store or reject. */
/**
 * The confirmation dialog's actions. Each resolves; a refused credential resolves with the reason
 * to show, and only a failed request rejects.
 */
const confirmation = {
  /** Sends a password or code from the dialog: confirmed, the waiting writes go again. */
  submit: (submission: SudoSubmission): Promise<confirmationActions.Submitted> =>
    runAction(confirmationActions.submit(confirmationGate, submission)),
  /** Starts a Google confirmation from the SPA page `returnTo`; the caller leaves on `navigate`. */
  startGoogle: (returnTo: string): Promise<confirmationActions.GoogleStart> =>
    runAction(confirmationActions.startGoogle(confirmationGate, returnTo)),
  /** Closes the dialog: the waiting writes fail unsent. */
  cancel: (): void => confirmationGate.cancel(),
  /** The SPA moved to another screen: the writes the old one sent fail unsent. */
  screenChanged: (): void => confirmationGate.screenChanged(),
  /**
   * The Google return: replays the kept writes once the server confirms their attempt and this
   * tab can claim them; trying again only claims them again. `signal` stops it (Discard, or
   * leaving the page); `onWait` hears that another tab holds the batch.
   */
  resumeAfterGoogle: (options?: {
    readonly signal?: AbortSignal;
    readonly onWait?: () => void;
  }): Promise<confirmationActions.GoogleReturn> =>
    runAction(confirmationActions.resumeAfterGoogle(confirmationGate, options)),
  /** How many writes the Google return still keeps, and their page; `null` when none. */
  kept: () => confirmationGate.kept(),
  /** Confirms with Google again for the writes still kept; the caller leaves on `navigate`. */
  confirmAgain: (): Promise<confirmationActions.GoogleAgain> =>
    runAction(confirmationActions.confirmAgain(confirmationGate)),
  /** Gives up on the writes still kept. */
  discardKept: (): void => confirmationActions.discardKept(confirmationGate),
  /**
   * Before a full-page action the server confirms first: `"go"` once a fresh confirmation is in
   * place (asking in the dialog when it isn't); otherwise the action doesn't go. `signal` stops it
   * (the control that asked went away): the dialog closes, and it rejects.
   */
  confirmFirst: (signal?: AbortSignal): Promise<confirmationActions.ConfirmFirst> =>
    runtime.runPromise(asAction(confirmationActions.confirmFirst(confirmationGate)), { signal }),
  /**
   * `/app/sudo/new`: whether a confirmation is fresh, and what the server holds for after it (a
   * look: nothing held is let go).
   */
  status: (): Promise<confirmationActions.SudoStatus> =>
    runAction(confirmationActions.sudoStatus()),
  /** `/app/sudo/new`: takes what the server holds, to act on it now (it's let go). */
  takeHeld: (): Promise<confirmationActions.SudoStatus> =>
    runAction(confirmationActions.takeHeld()),
  /** `/app/sudo/new`: confirms with a credential; nothing waits in memory to go again. */
  confirmHere: (submission: SudoSubmission): Promise<confirmationActions.SudoHere> =>
    runAction(confirmationActions.confirmHere(confirmationGate, submission)),
  /** `/app/sudo/new`: starts Google with no writes kept; the return asks the server what it holds. */
  googleHere: (): Promise<confirmationActions.GoogleStart> =>
    runAction(confirmationActions.googleHere(confirmationGate)),
};

/**
 * Calls `listener` whenever the welcome card and guide may have changed for this viewer: an
 * administrator's save reaches every client as `workspace.updated` (the branding event), and a
 * resync of the `user` topic may have skipped one.
 */
export function onWelcomeStale(listener: () => void): () => void {
  const offEvents = onSyncEvents((events) => {
    if (events.some((event) => event.type === "workspace.updated")) {
      listener();
    }
  });

  const offResync = onResync((topics) => {
    if (topics.includes("user")) {
      listener();
    }
  });

  return () => {
    offEvents();
    offResync();
  };
}

export const actions = {
  swarm: {
    board: (roomId: number, signal?: AbortSignal) => runAction(swarmApi.board(roomId), signal),
    enable: (roomId: number, enabled: boolean) => runAction(swarmApi.enable(roomId, enabled)),
    enroll: (roomId: number, agentId: number, enrolled: boolean) =>
      runAction(swarmApi.enroll(roomId, agentId, enrolled)),
    work: (taskId: number, signal?: AbortSignal) => runAction(swarmApi.work(taskId), signal),
    create: (taskId: number, input: CreateSwarmTask) => runAction(swarmApi.create(taskId, input)),
    reopen: (taskId: number, expectedAttempt: number) =>
      runAction(swarmApi.reopen(taskId, { expectedAttempt })),
    replaceDependencies: (taskId: number, requiresIds: number[]) =>
      runAction(swarmApi.replaceDependencies(taskId, { requiresIds })),
    updateBudget: (taskId: number, budget: SwarmBudgetInput) =>
      runAction(swarmApi.updateBudget(taskId, budget)),
    clearHold: (taskId: number) => runAction(swarmApi.clearHold(taskId)),
  },
  chatSounds: { listen: listenForChatSounds, play: playChatSound },
  messageChimes: { follow: followMessageChimes, view: holdChimeView },
  boards: {
    automations: (roomId: number): Promise<BoardAutomations> =>
      runAction(boardActions.automations(roomId)),
    addTagRule: (roomId: number, input: CreateBoardTagRule): Promise<BoardAutomations> =>
      runAction(boardActions.addTagRule(roomId, input)),
    removeTagRule: (roomId: number, ruleId: number): Promise<BoardAutomations> =>
      runAction(boardActions.removeTagRule(roomId, ruleId)),
    saveSlaTimers: (roomId: number, input: UpdateBoardSlaTimers): Promise<BoardAutomations> =>
      runAction(boardActions.saveSlaTimers(roomId, input)),
    open: (roomId: number, query: BoardQuery): Promise<void> =>
      runAction(boardActions.open(roomId, query)),
    loadMore: (roomId: number): Promise<void> => runAction(boardActions.loadMore(roomId)),
    postForm: (roomId: number): Promise<BoardPostForm> => runAction(boardActions.postForm(roomId)),
    tagCatalog: (roomId: number): Promise<BoardTagCatalog> =>
      runAction(boardActions.tagCatalog(roomId)),
    createTag: (roomId: number, input: SaveBoardTag): Promise<BoardTagCatalog> =>
      runAction(boardActions.createTag(roomId, input)),
    updateTag: (roomId: number, tagId: number, input: SaveBoardTag): Promise<BoardTagCatalog> =>
      runAction(boardActions.updateTag(roomId, tagId, input)),
    deleteTag: (roomId: number, tagId: number): Promise<BoardTagCatalog> =>
      runAction(boardActions.deleteTag(roomId, tagId)),
    reorderTags: (roomId: number, tagIds: readonly number[]): Promise<BoardTagCatalog> =>
      runAction(boardActions.reorderTags(roomId, tagIds)),
    updateTagPolicy: (roomId: number, input: UpdateBoardTagPolicy): Promise<BoardTagCatalog> =>
      runAction(boardActions.updateTagPolicy(roomId, input)),
    createPost: (roomId: number, input: boardActions.BoardPostInput): Promise<ThreadDetail> =>
      runAction(boardActions.createPost(roomId, input)),
  },
  messages,
  drive: {
    preparePicker: async () => prepareGooglePicker(await runAction(drivePickerConfig())),
    search: (query: string): Promise<DriveFileList> => runAction(searchDriveFiles(query)),
    recipients: (roomId: number): Promise<DriveRecipientList> => runAction(driveRecipients(roomId)),
    share: (
      roomId: number,
      fileId: string,
      recipients: readonly { readonly id: string; readonly email: string }[],
      attachedFileIds: readonly string[],
    ): Promise<DriveShare> =>
      runAction(shareDriveFile(roomId, fileId, recipients, attachedFileIds)),
  },
  threads,
  activity,
  saved,
  scheduled,
  work,
  agents,
  approvals,
  ledger,
  search,
  organize,
  workspaceLayout,
  rooms,
  announcements,
  cards,
  events,
  confirmation,

  endpointUrl: (path: string): Promise<string> => runtime.runPromise(endpointUrl(path)),

  /** Loads the people among `ids` the store doesn't hold yet. */
  ensureUsers: (ids: readonly number[]): Promise<void> =>
    runAction(messageViewActions.ensureUsers(ids)),

  /**
   * Loads boot data, me and the sidebar, then starts the sync engine while presence loads.
   * Idempotent; the promise rejects (and a later call tries again) only when boot data or `me`
   * can't be had.
   */
  start(): Promise<void> {
    started ??= runtime.runPromise(session.start()).then(
      (readPresence) => {
        // Before the engine's first `hello`, which counts as input.
        withBuiltPresence(attachQueuedActiveListeners);
        runtime.runFork(runEngine);
        runtime.runFork(readPresence);
        // Runs once per page: `started` is kept after it succeeds.
        keepPushSubscriptionFresh();
      },
      (error: Error) => {
        started = null;

        throw error;
      },
    );

    return started;
  },

  /** Reloads as the account signed in now, dropping what this tab kept for the last one. */
  reloadForNewSignIn,

  /** Subscribes, says present, and loads the room's detail and first page. */
  openRoom: (roomId: number, focusMessageId: number | null): Promise<void> =>
    runtime.runPromise(session.openRoom(roomId, focusMessageId)),

  /**
   * Joins an open room from its preview, then loads the visit on screen (around that visit's
   * focus) and adds the sidebar row when the membership is visible.
   */
  joinOpenRoom: (roomId: number): Promise<void> => runtime.runPromise(session.joinOpenRoom(roomId)),

  /** A page of the open rooms anyone may join, best match for `query` first. */
  browseChannels: (
    query: string,
    cursor: string | null,
    filter: ChannelFilter,
  ): Promise<ChannelDirectory> => runAction(browseChannels(query, cursor, filter)),

  /** The workspace's welcome card and server guide, with only the rooms this viewer can reach. */
  welcome: (): Promise<WorkspaceWelcome> => runAction(readWelcome()),

  /** Loads an open room again (its Try again); doesn't subscribe or say present a second time. */
  reloadRoom: (roomId: number, focusMessageId: number | null): Promise<void> =>
    runtime.runPromise(session.reloadRoom(roomId, focusMessageId)),

  /** Releases the room's topic, says absent, clears the unread divider. */
  closeRoom(roomId: number): void {
    runtime.runFork(session.closeRoom(roomId));
  },

  loadOlder: (roomId: number): Promise<void> => runtime.runPromise(session.loadOlder(roomId)),

  loadNewer: (roomId: number): Promise<void> => runtime.runPromise(session.loadNewer(roomId)),

  /** Loads the window around a message the open room hasn't loaded. */
  loadAround: (roomId: number, messageId: number): Promise<void> =>
    runtime.runPromise(session.loadAround(roomId, messageId)),

  jumpToPresent: (roomId: number): Promise<void> =>
    runtime.runPromise(session.jumpToPresent(roomId)),

  /** Sends optimistically (to a thread with `options.threadId`): the pending row shows at once. */
  send(roomId: number, markdown: string, options?: SendOptions): void {
    runtime.runFork(session.send(roomId, markdown, options));
  },

  /** Sends a failed message again with the same client id. */
  retry(clientMessageId: string): void {
    runtime.runFork(Outbox.use((outbox) => outbox.retry(clientMessageId)));
  },

  /** Drops a pending or failed message. */
  discard(clientMessageId: string): void {
    runtime.runFork(Outbox.use((outbox) => outbox.discard(clientMessageId)));
  },

  /** Clears the room's unread state here at once, then on the server. */
  markRead: (roomId: number): Promise<void> => runAction(session.markRead(roomId)),

  /** Explicitly marks rooms read (root, threads, and message inbox items). */
  markRoomsRead: (roomIds: readonly number[]): Promise<void> =>
    runAction(session.markRoomsRead(roomIds)),

  /**
   * Call on each keystroke (`true`) and on blur/clear (`false`); throttled to 1 per 3 s. In a
   * thread's composer pass its id: the indicator is per thread.
   */
  setTyping(roomId: number, on: boolean, threadId: number | null = null): void {
    const conv = threadId === null ? `room:${roomId}` : `thread:${threadId}`;

    runtime.runFork(Typing.use((typing) => typing.set(conv, on)));
  },

  /** The person did something (typed, clicked, scrolled): the next heartbeat says active. */
  noteActivity(): void {
    runtime.runFork(
      Presence.use((presence) =>
        Effect.suspend(() => {
          attachQueuedActiveListeners(presence);

          return presence.noteActivity;
        }),
      ),
    );
  },

  /**
   * Whether the person used this tab within `IDLE_AFTER_MS`: only then does a message arriving
   * on screen count as read. False before the sync services exist.
   */
  isRecentlyActive(): boolean {
    const exit = withBuiltPresence((presence) => presence.isRecentlyActive());

    return exit !== null && Exit.isSuccess(exit) && exit.value;
  },

  /**
   * Calls `listener` each time the tab turns recently active again; returns the unsubscribe,
   * which may be called any number of times. Registering before the runtime exists doesn't
   * build it: the listener waits for `start` (or the first input) to hand it to `Presence`.
   */
  onActive(listener: () => void): () => void {
    // Each registration is its own, even for a listener registered twice.
    const registration: ActiveRegistration = { listener: () => listener(), stop: null };

    const exit = withBuiltPresence((presence) => {
      attachQueuedActiveListeners(presence);
      registration.stop = presence.onActive(registration.listener);
    });

    if (exit === null || Exit.isFailure(exit)) {
      queuedActiveListeners.add(registration);
    }

    return () => {
      queuedActiveListeners.delete(registration);
      registration.stop?.();
      registration.stop = null;
    };
  },
};

export type { BoardPostInput } from "./board-actions.ts";
