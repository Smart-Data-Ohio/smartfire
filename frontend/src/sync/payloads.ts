/**
 * The checks a sync event's `data` passes before the store applies it: one per event type, each
 * covering every field of the payload type `src/gen` names for it and the nested objects the store
 * reads. A payload that fails is dropped on its own, so one malformed event can't throw inside a
 * reducer and take the rest of its batch with it.
 */
import { isRoomDocAuthor } from "../api/errors.ts";
import {
  arrayOf,
  byKind,
  fieldsOf,
  type Guard,
  isBoolean,
  isInt,
  isJson,
  isRecord,
  isString,
  literal,
  nullOr,
  optional,
  recordOf,
  struct,
} from "../api/json.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ActivityItemChanged } from "../gen/ActivityItemChanged.ts";
import type { ActivityItemRemoved } from "../gen/ActivityItemRemoved.ts";
import type { ActivityItemsRead } from "../gen/ActivityItemsRead.ts";
import type { ActivitySource } from "../gen/ActivitySource.ts";
import type { AgentApproval } from "../gen/AgentApproval.ts";
import type { AgentStatusChanged } from "../gen/AgentStatusChanged.ts";
import type { AgentStep } from "../gen/AgentStep.ts";
import type { AgentStepsChanged } from "../gen/AgentStepsChanged.ts";
import type { AnnouncementSource } from "../gen/AnnouncementSource.ts";
import type { AppearanceSettings } from "../gen/AppearanceSettings.ts";
import type { ApprovalUpdated } from "../gen/ApprovalUpdated.ts";
import type { Attachment } from "../gen/Attachment.ts";
import type { BlockState } from "../gen/BlockState.ts";
import type { Boost } from "../gen/Boost.ts";
import type { CallSettings } from "../gen/CallSettings.ts";
import type { Connection } from "../gen/Connection.ts";
import type { CustomStyles } from "../gen/CustomStyles.ts";
import type { DriveFileCard } from "../gen/DriveFileCard.ts";
import type { EventCard } from "../gen/EventCard.ts";
import type { EventsChanged } from "../gen/EventsChanged.ts";
import type { FizzyCardRef } from "../gen/FizzyCardRef.ts";
import type { GithubCardRef } from "../gen/GithubCardRef.ts";
import type { GoogleIntegration } from "../gen/GoogleIntegration.ts";
import type { HuddleAfkMoved } from "../gen/HuddleAfkMoved.ts";
import type { HuddleNotice } from "../gen/HuddleNotice.ts";
import type { HuddleParticipant } from "../gen/HuddleParticipant.ts";
import type { HuddlePresence } from "../gen/HuddlePresence.ts";
import type { HuddleRing } from "../gen/HuddleRing.ts";
import type { HuddleRoleChanged } from "../gen/HuddleRoleChanged.ts";
import type { HuddleSoundboardPlayed } from "../gen/HuddleSoundboardPlayed.ts";
import type { IntegrationSettings } from "../gen/IntegrationSettings.ts";
import type { LinkCard } from "../gen/LinkCard.ts";
import type { LinkedinCard } from "../gen/LinkedinCard.ts";
import type { Membership } from "../gen/Membership.ts";
import type { MessageCard } from "../gen/MessageCard.ts";
import type { MessageCards } from "../gen/MessageCards.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { MessageNotified } from "../gen/MessageNotified.ts";
import type { MessageReactions } from "../gen/MessageReactions.ts";
import type { MessageRemoved } from "../gen/MessageRemoved.ts";
import type { MessageSound } from "../gen/MessageSound.ts";
import type { MessageWebhook } from "../gen/MessageWebhook.ts";
import type { NotificationSettings } from "../gen/NotificationSettings.ts";
import type { PinState } from "../gen/PinState.ts";
import type { Poll } from "../gen/Poll.ts";
import type { PollBallot } from "../gen/PollBallot.ts";
import type { PollOption } from "../gen/PollOption.ts";
import type { PollUpdated } from "../gen/PollUpdated.ts";
import type { ProfileSettings } from "../gen/ProfileSettings.ts";
import type { QuoteCard } from "../gen/QuoteCard.ts";
import type { QuotePreview } from "../gen/QuotePreview.ts";
import type { Reaction } from "../gen/Reaction.ts";
import type { Room } from "../gen/Room.ts";
import type { RoomCategory } from "../gen/RoomCategory.ts";
import type { RoomCategoryRemoved } from "../gen/RoomCategoryRemoved.ts";
import type { RoomDocUpdated } from "../gen/RoomDocUpdated.ts";
import type { RoomFilesChanged } from "../gen/RoomFilesChanged.ts";
import type { RoomRead } from "../gen/RoomRead.ts";
import type { RoomUnread } from "../gen/RoomUnread.ts";
import type { SavedChanged } from "../gen/SavedChanged.ts";
import type { SavedItem } from "../gen/SavedItem.ts";
import type { ScheduledAttachment } from "../gen/ScheduledAttachment.ts";
import type { ScheduledMessage } from "../gen/ScheduledMessage.ts";
import type { ScheduledMessageRemoved } from "../gen/ScheduledMessageRemoved.ts";
import type { Settings } from "../gen/Settings.ts";
import type { SidebarLastMessage } from "../gen/SidebarLastMessage.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";
import type { SidebarRowRemoved } from "../gen/SidebarRowRemoved.ts";
import type { SpinOffOrigin } from "../gen/SpinOffOrigin.ts";
import type { StageMember } from "../gen/StageMember.ts";
import type { StageState } from "../gen/StageState.ts";
import type { StageStream } from "../gen/StageStream.ts";
import type { StageStreamStopped } from "../gen/StageStreamStopped.ts";
import type { StatusSettings } from "../gen/StatusSettings.ts";
import type { SummarySettings } from "../gen/SummarySettings.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import type { TasksChanged } from "../gen/TasksChanged.ts";
import type { Thread } from "../gen/Thread.ts";
import type { ThreadGithubUpdated } from "../gen/ThreadGithubUpdated.ts";
import type { ThreadIndicator } from "../gen/ThreadIndicator.ts";
import type { ThreadIndicatorChanged } from "../gen/ThreadIndicatorChanged.ts";
import type { ThreadRead } from "../gen/ThreadRead.ts";
import type { ThreadRemoved } from "../gen/ThreadRemoved.ts";
import type { ThreadSpinOffsUpdated } from "../gen/ThreadSpinOffsUpdated.ts";
import type { ThreadSummariesUpdated } from "../gen/ThreadSummariesUpdated.ts";
import type { ThreadUnread } from "../gen/ThreadUnread.ts";
import type { Typing } from "../gen/Typing.ts";
import type { User } from "../gen/User.ts";
import type { UserPresence } from "../gen/UserPresence.ts";
import type { WorkspaceBranding } from "../gen/WorkspaceBranding.ts";
import type { WorkspaceCategory } from "../gen/WorkspaceCategory.ts";
import type { WorkspaceLayout } from "../gen/WorkspaceLayout.ts";
import type { WorkspaceRoomPosition } from "../gen/WorkspaceRoomPosition.ts";
import type { XMedia } from "../gen/XMedia.ts";
import type { XPostCard } from "../gen/XPostCard.ts";
import type { XQuote } from "../gen/XQuote.ts";

const nullableString = nullOr(isString);

const nullableInt = nullOr(isInt);

const ints = arrayOf(isInt);

const strings = arrayOf(isString);

/** A nested object the store passes along without reading into. */
const object = isRecord;

const nullableObject = nullOr(isRecord);

/**
 * A tagged object whose kinds the server may grow (cards, stickers): the views fall back on a
 * kind they don't know, so only the tag is checked.
 */
const tagged = struct({ kind: isString });

const user = fieldsOf<User>({
  id: isInt,
  name: isString,
  role: isString,
  status: isString,
  bio: nullableString,
  avatarUrl: isString,
  hasAvatar: isBoolean,
  customStatus: nullableObject,
  avatarIcon: nullableObject,
  agent: nullableObject,
  botAvatar: nullableObject,
  createdAt: isString,
  updatedAt: isString,
  accountName: isString,
  pronouns: nullableString,
  bannerUrl: nullableString,
  bannerStillUrl: nullableString,
});

const attachment = fieldsOf<Attachment>({
  id: optional(isInt),
  spoiler: isBoolean,
  filename: isString,
  contentType: isString,
  byteSize: isInt,
  width: nullableInt,
  height: nullableInt,
  preview: isString,
  url: isString,
  downloadUrl: isString,
  thumbnailUrl: nullableString,
});

const reaction = fieldsOf<Reaction>({
  content: isString,
  title: isString,
  imageUrl: nullableString,
  reactorIds: ints,
});

const boost = fieldsOf<Boost>({
  id: isInt,
  boosterId: isInt,
  content: isString,
  createdAt: isString,
});

const threadIndicator = fieldsOf<ThreadIndicator>({
  threadId: isInt,
  visibility: isString,
  replyCount: isInt,
  lastReplyAt: isString,
  replierIds: ints,
});

const pollOption = fieldsOf<PollOption>({
  id: isInt,
  label: isString,
  votes: isInt,
  voterIds: ints,
  media: optional(tagged),
});

const poll = fieldsOf<Poll>({
  id: isInt,
  messageId: isInt,
  asOf: isString,
  multiple: isBoolean,
  anonymous: isBoolean,
  closesAt: nullableString,
  closedAt: nullableString,
  closed: isBoolean,
  totalVotes: isInt,
  options: arrayOf(pollOption),
});

const agentStep = fieldsOf<AgentStep>({
  id: isInt,
  messageId: isInt,
  name: isString,
  status: isString,
  inputSummary: nullableString,
  outputSummary: nullableString,
  durationMs: nullableInt,
  position: isInt,
  createdAt: isString,
  updatedAt: isString,
});

const messageSound = fieldsOf<MessageSound>({
  name: isString,
  url: isString,
  presentation: tagged,
});

const announcementSource = fieldsOf<AnnouncementSource>({
  roomId: isInt,
  messageId: isInt,
  roomName: nullableString,
});

const messageWebhook = fieldsOf<MessageWebhook>({
  name: isString,
  username: nullableString,
  avatarUrl: nullableString,
});

/**
 * A message's cards as sent, each left unchecked: `withReadableCards` and `withReadableMessageCards`
 * keep the readable ones, so one malformed card is skipped without dropping its message.
 */
const cards = arrayOf(isJson);

const spinOffOrigin = fieldsOf<SpinOffOrigin>({
  id: isInt,
  sourceMessageId: isInt,
  sourceRoomId: isInt,
  sourceThreadId: nullableInt,
  title: isString,
  spinOffTitle: isString,
  canRename: isBoolean,
});

/** A message as sync events and the send endpoints carry it. */
export const isMessage = fieldsOf<MessageDTO>({
  id: isInt,
  roomId: isInt,
  threadId: nullableInt,
  creatorId: isInt,
  ignored: optional(isBoolean),
  clientMessageId: isString,
  bodyHtml: isString,
  sticker: optional(tagged),
  sound: nullOr(messageSound),
  markdownSource: nullableString,
  systemNote: isBoolean,
  action: isBoolean,
  streaming: isBoolean,
  embedsSuppressed: isBoolean,
  replyToMessageId: nullableInt,
  replyTargetDeletedAt: optional(nullableString),
  forwardedFromMessageId: nullableInt,
  forwardedAt: nullableString,
  forwardNote: nullableString,
  editedAt: nullableString,
  attachment: nullOr(attachment),
  attachments: optional(arrayOf(attachment)),
  reactions: arrayOf(reaction),
  boosts: arrayOf(boost),
  pinned: isBoolean,
  thread: nullOr(threadIndicator),
  poll: nullOr(poll),
  cards,
  cardsAsOf: isString,
  steps: arrayOf(agentStep),
  createdAt: isString,
  updatedAt: isString,
  published: optional(isBoolean),
  announcementCopy: optional(isBoolean),
  announcementSource: optional(nullOr(announcementSource)),
  spunOffFrom: optional(spinOffOrigin),
  embeds: nullOr(arrayOf(object)),
  webhook: nullOr(messageWebhook),
});

const thread = fieldsOf<Thread>({
  id: isInt,
  roomId: isInt,
  parentMessageId: nullableInt,
  creatorId: isInt,
  name: isString,
  status: isString,
  visibility: isString,
  replyCount: isInt,
  lastActivityAt: isString,
  autoArchiveAfterMinutes: isInt,
  createdAt: isString,
});

const activitySource = fieldsOf<ActivitySource>({
  sourceType: isString,
  sourceId: isInt,
  roomId: nullableInt,
  threadId: nullableInt,
  messageId: nullableInt,
  eventId: nullableInt,
  creatorId: nullableInt,
  ignored: optional(isBoolean),
  title: isString,
  body: isString,
  occurredAt: isString,
  approvalStatus: nullableString,
  budgetCap: nullableString,
  path: isString,
});

const activityItem = fieldsOf<ActivityItem>({
  id: isInt,
  eventType: isString,
  state: isString,
  readAt: nullableString,
  handledAt: nullableString,
  createdAt: isString,
  updatedAt: isString,
  source: activitySource,
});

const agentApproval = fieldsOf<AgentApproval>({
  id: isInt,
  agentId: isInt,
  agentUserId: isInt,
  roomId: nullableInt,
  roomName: nullableString,
  action: isString,
  summary: isString,
  outgoingTexts: arrayOf(struct({ label: isString, text: isString })),
  status: isString,
  expiresAt: isString,
  createdAt: isString,
  decidedById: nullableInt,
  decidedAt: nullableString,
  decisionNote: nullableString,
  githubLogin: nullableString,
  fizzyUserName: nullableString,
  adminOnly: isBoolean,
  approvable: isBoolean,
  deniable: isBoolean,
  updatedAt: isString,
});

const savedItem = fieldsOf<SavedItem>({
  id: isInt,
  messageId: isInt,
  status: isString,
  remindAt: nullableString,
  remindedAt: nullableString,
  createdAt: isString,
});

const quotePreview = fieldsOf<QuotePreview>({
  messageId: isInt,
  roomId: isInt,
  threadId: nullableInt,
  creatorId: isInt,
  authorName: isString,
  roomLabel: isString,
  excerpt: isString,
  createdAt: isString,
});

/** A card of kind `K`: its `data` checked with `data`. */
const cardOf = <K extends MessageCard["kind"]>(
  data: Guard<Extract<MessageCard, { kind: K }>["data"]>,
) => struct({ data });

const xMedia = fieldsOf<XMedia>({
  kind: literal(["photo", "video", "gif"]),
  url: isString,
  thumbnailUrl: nullableString,
  width: nullableInt,
  height: nullableInt,
  alt: nullableString,
});

const xQuote = fieldsOf<XQuote>({
  url: nullableString,
  authorName: nullableString,
  authorHandle: nullableString,
  text: nullableString,
});

/**
 * A card this build can read: a kind it knows, with every field of that kind's `data`. A newer
 * kind, or a known kind whose `data` is malformed, is skipped (`MessageCard`'s contract), so a
 * reducer that reads a card's ids can't throw on it.
 */
export const isReadableCard = byKind<MessageCard>({
  drive: cardOf<"drive">(fieldsOf<DriveFileCard>({ fileId: isString, url: isString })),
  github: cardOf<"github">(
    fieldsOf<GithubCardRef>({
      pullRequestId: isInt,
      owner: isString,
      repo: isString,
      number: isInt,
      url: isString,
    }),
  ),
  x: cardOf<"x">(
    fieldsOf<XPostCard>({
      fetch: literal(["loading", "loaded", "failed"]),
      postId: isString,
      url: isString,
      authorName: isString,
      authorHandle: nullableString,
      authorAvatarUrl: nullableString,
      text: nullableString,
      postedAt: nullableString,
      replies: nullableInt,
      reposts: nullableInt,
      likes: nullableInt,
      media: arrayOf(xMedia),
      quote: nullOr(xQuote),
    }),
  ),
  event: cardOf<"event">(
    fieldsOf<EventCard>({
      eventId: isInt,
      roomId: isInt,
      title: isString,
      organizerId: isInt,
      startsAt: isString,
      endsAt: nullableString,
      timeZone: isString,
      recurring: isBoolean,
      cancelled: isBoolean,
      venueRoomId: nullableInt,
      venueName: nullableString,
      meetLink: nullableString,
    }),
  ),
  fizzy: cardOf<"fizzy">(
    fieldsOf<FizzyCardRef>({
      fizzyCardId: isInt,
      accountId: isString,
      number: isInt,
      url: isString,
    }),
  ),
  quote: cardOf<"quote">(
    fieldsOf<QuoteCard>({ referenceId: isInt, preview: nullOr(quotePreview) }),
  ),
  linkedin: cardOf<"linkedin">(
    fieldsOf<LinkedinCard>({
      url: isString,
      title: nullableString,
      description: nullableString,
      imageUrl: nullableString,
      embedUrl: nullableString,
    }),
  ),
  link: cardOf<"link">(
    fieldsOf<LinkCard>({
      url: isString,
      siteName: nullableString,
      title: nullableString,
      description: nullableString,
      imageUrl: nullableString,
    }),
  ),
});

const scheduledAttachment = fieldsOf<ScheduledAttachment>({ attachment, signedId: isString });

const scheduledMessage = fieldsOf<ScheduledMessage>({
  id: isInt,
  roomId: isInt,
  threadId: nullableInt,
  replyToMessageId: nullableInt,
  replyTarget: nullOr(quotePreview),
  markdownSource: isString,
  excerpt: isString,
  sendAt: isString,
  state: isString,
  sendable: isBoolean,
  sentAt: nullableString,
  sentMessageId: nullableInt,
  droppedAt: nullableString,
  dropReason: nullableString,
  createdAt: isString,
  attachments: arrayOf(scheduledAttachment),
});

const profileSettings = fieldsOf<ProfileSettings>({
  userId: isInt,
  name: isString,
  emailAddress: nullableString,
  bio: nullableString,
  avatarUrl: isString,
  avatarAttached: isBoolean,
  hasPassword: isBoolean,
  githubLogin: nullableString,
  githubVerified: isBoolean,
  bot: isBoolean,
  pronouns: nullableString,
  nickname: nullableString,
  bannerUrl: nullableString,
  bannerStillUrl: nullableString,
});

const appearanceSettings = fieldsOf<AppearanceSettings>({
  theme: isString,
  textSize: isString,
  timeZone: nullableString,
  timeZones: arrayOf(struct({ label: isString, value: isString })),
  appearancePreferences: isJson,
});

const nullableStrings = recordOf(nullableString);

const notificationSettings = fieldsOf<NotificationSettings>({
  defaultNotificationLevel: isString,
  roomNotificationLevels: nullableStrings,
  roomMuteUntil: nullableStrings,
  roomCategoryMuteUntil: nullableStrings,
  workspaceCategoryMuteUntil: nullableStrings,
  dndEnabled: isBoolean,
  quietHoursEnabled: isBoolean,
  quietHoursStart: nullableString,
  quietHoursEnd: nullableString,
  meetingDndEnabled: isBoolean,
  oooNotifyEnabled: isBoolean,
  allowedPeople: arrayOf(struct({ userId: isInt, name: isString })),
  keywordAlerts: strings,
  inbox: arrayOf(
    struct({ key: isString, label: isString, description: isString, enabled: isBoolean }),
  ),
  messageSound: isBoolean,
  messageSoundUrl: nullableString,
  messageSoundVolume: isInt,
  messageChimeVolume: isInt,
});

const statusSettings = fieldsOf<StatusSettings>({
  presenceSetting: isString,
  customStatusEmoji: nullableString,
  customStatusText: nullableString,
  customStatusExpiresAt: nullableString,
  meetingStatusEnabled: isBoolean,
  oooCalendarEnabled: isBoolean,
  oooUntil: nullableString,
  oooManual: isBoolean,
  oooNote: nullableString,
  calendarError: nullableString,
});

const callSettings = fieldsOf<CallSettings>({ voiceMode: isString, pushToTalkKey: nullableString });

const googleIntegration = fieldsOf<GoogleIntegration>({
  signInConfigured: isBoolean,
  identityEmail: nullableString,
  calendarConfigured: isBoolean,
  connected: isBoolean,
  calendar: isBoolean,
  drive: isBoolean,
  email: nullableString,
});

type ConnectionIn<State extends Connection["state"]> = Extract<Connection, { state: State }>;

const connectionStates = {
  missing: fieldsOf<ConnectionIn<"missing">>({ state: isString }),
  rejected: fieldsOf<ConnectionIn<"rejected">>({ state: isString, reason: nullableString }),
  connected: fieldsOf<ConnectionIn<"connected">>({
    state: isString,
    name: isString,
    workspace: nullableString,
    appToken: isBoolean,
  }),
} as const satisfies { readonly [State in Connection["state"]]: Guard<ConnectionIn<State>> };

const hasState = struct({ state: isString });

/**
 * A GitHub or Fizzy connection: a state this build knows has that state's fields; a newer state
 * passes on its tag alone (the settings screen falls back on a state it doesn't know).
 */
const connection: Guard<Connection> = (value): value is Connection => {
  if (!hasState(value)) return false;

  const known = Object.entries(connectionStates).find(([state]) => state === value.state);

  return known === undefined || known[1](value);
};

export const integrationSettings = fieldsOf<IntegrationSettings>({
  google: googleIntegration,
  github: connection,
  githubAppConfigured: isBoolean,
  fizzy: connection,
  managePath: isString,
  slackImportPath: isString,
});

const summarySettings = fieldsOf<SummarySettings>({
  summaryAgentId: nullableInt,
  summaryPrompt: isString,
  maxPromptChars: isInt,
});

const settings = fieldsOf<Settings>({
  revision: isInt,
  evaluatedAt: isString,
  profile: profileSettings,
  appearance: appearanceSettings,
  notifications: notificationSettings,
  status: statusSettings,
  calls: callSettings,
  integrations: integrationSettings,
  summary: optional(summarySettings),
});

const room = fieldsOf<Room>({
  id: isInt,
  kind: isString,
  name: nullableString,
  iconName: nullableString,
  creatorId: isInt,
  createdAt: isString,
  updatedAt: isString,
  topic: nullableString,
  voiceBitrate: nullableInt,
  voiceUserLimit: nullableInt,
  announcement: optional(isBoolean),
  postingMode: optional(literal(["normal", "human_only", "agent_only", "admin_only"])),
});

export const membership = fieldsOf<Membership>({
  id: isInt,
  roomId: isInt,
  userId: isInt,
  involvement: isString,
  unreadAt: nullableString,
  lastReadMessageId: nullableInt,
  roomCategoryId: nullableInt,
  favoritePosition: nullableInt,
  stageRole: nullableString,
});

const sidebarLastMessage = fieldsOf<SidebarLastMessage>({
  creatorId: isInt,
  excerpt: isString,
  createdAt: isString,
  ignored: optional(isBoolean),
});

const sidebarRow = fieldsOf<SidebarRow>({
  revision: isInt,
  evaluatedAt: isString,
  room,
  membership,
  displayName: isString,
  sidebarDisplayName: isString,
  directMemberIds: ints,
  unreadCount: isInt,
  mentionCount: isInt,
  notificationCount: isInt,
  threadNotificationCount: isInt,
  lastMessage: optional(sidebarLastMessage),
  refreshRoom: optional(isBoolean),
  noteToSelf: optional(isBoolean),
  groupCapable: optional(isBoolean),
});

const stageMember = fieldsOf<StageMember>({
  membershipId: isInt,
  userId: isInt,
  role: isString,
  handRaisedAt: nullableString,
  serverMuted: isBoolean,
});

const stageStream = fieldsOf<StageStream>({
  id: isInt,
  membershipId: isInt,
  userId: isInt,
  identity: nullableString,
  quality: isString,
  startedAt: isString,
});

const huddleParticipant = fieldsOf<HuddleParticipant>({
  userId: isInt,
  membershipId: isInt,
  identities: strings,
  serverMuted: isBoolean,
});

const huddleNotice = byKind<HuddleNotice>({
  joined: fieldsOf<Omit<Extract<HuddleNotice, { kind: "joined" }>, "kind">>({
    roomId: isInt,
    roomName: isString,
    userId: isInt,
    userName: isString,
    inCall: isBoolean,
    rejoin: isBoolean,
    unchanged: optional(isBoolean),
  }),
  left: fieldsOf<Omit<Extract<HuddleNotice, { kind: "left" }>, "kind">>({
    roomId: isInt,
    roomName: isString,
    userId: isInt,
    userName: isString,
    unchanged: optional(isBoolean),
  }),
  ended: fieldsOf<Omit<Extract<HuddleNotice, { kind: "ended" }>, "kind">>({ roomId: isInt }),
});

const workspaceCategory = fieldsOf<WorkspaceCategory>({
  id: isInt,
  name: isString,
  position: isInt,
});

const workspaceRoomPosition = fieldsOf<WorkspaceRoomPosition>({
  roomId: isInt,
  workspaceCategoryId: nullableInt,
  position: nullableInt,
});

/** Only `roomId` changes for these: the store refetches what they name. */
const roomOnly = { roomId: isInt } as const;

/** For each event type, the check its payload passes; `tsc` keeps it in step with `SyncEvent`. */
export const payloads = {
  "activity.item": fieldsOf<ActivityItemChanged>({
    item: nullOr(activityItem),
    unreadCount: isInt,
    unreadRevision: isInt,
    evaluatedAt: isString,
  }),
  "activity.read": fieldsOf<ActivityItemsRead>({
    itemIds: nullOr(ints),
    readAt: isString,
    readRevision: isInt,
    unreadCount: isInt,
    unreadRevision: isInt,
    evaluatedAt: isString,
  }),
  "activity.removed": fieldsOf<ActivityItemRemoved>({
    id: isInt,
    additionalIds: optional(ints),
    unreadCount: isInt,
    unreadRevision: isInt,
    evaluatedAt: isString,
  }),
  "agent.status": fieldsOf<AgentStatusChanged>({
    agentId: isInt,
    userId: isInt,
    status: isString,
    statusNote: nullableString,
    statusChangedAt: nullableString,
    suspended: isBoolean,
    paused: isBoolean,
    workingPresence: nullableString,
    workingPresenceExpiresAt: nullableString,
    updatedAt: isString,
  }),
  "agent.steps": fieldsOf<AgentStepsChanged>({
    roomId: isInt,
    messageId: isInt,
    threadId: nullableInt,
    steps: arrayOf(agentStep),
  }),
  "approval.updated": fieldsOf<ApprovalUpdated>({ approval: agentApproval, users: arrayOf(user) }),
  "blocks.updated": fieldsOf<BlockState>({
    viewerId: isInt,
    userId: isInt,
    ignoredByMe: isBoolean,
    revision: isInt,
  }),
  "events.changed": fieldsOf<EventsChanged>(roomOnly),
  "huddle.afk.moved": fieldsOf<HuddleAfkMoved>({
    identity: isString,
    sourceRoomId: isInt,
    roomId: isInt,
    roomName: isString,
    timeoutMinutes: isInt,
  }),
  "huddle.notice": huddleNotice,
  "huddle.presence": fieldsOf<HuddlePresence>({
    roomId: isInt,
    participants: arrayOf(huddleParticipant),
    live: isBoolean,
  }),
  "huddle.ring": fieldsOf<HuddleRing>({
    activityItemId: nullableInt,
    event: isString,
    state: isString,
    roomId: isInt,
    roomName: isString,
    callerName: isString,
    silent: isBoolean,
    unchanged: optional(isBoolean),
  }),
  "huddle.role": fieldsOf<HuddleRoleChanged>({
    roomId: isInt,
    stageRole: nullableString,
    serverMuted: isBoolean,
  }),
  "huddle.soundboard": fieldsOf<HuddleSoundboardPlayed>({
    roomId: isInt,
    soundId: isInt,
    userId: isInt,
    identity: isString,
    playedAt: isString,
  }),
  "message.cards": fieldsOf<MessageCards>({
    messageId: isInt,
    roomId: isInt,
    threadId: nullableInt,
    cards,
    asOf: isString,
  }),
  "message.created": isMessage,
  "message.notified": fieldsOf<MessageNotified>({
    messageId: isInt,
    roomId: isInt,
    threadId: nullableInt,
    ignored: optional(isBoolean),
  }),
  "message.pinned": fieldsOf<PinState>({
    messageId: isInt,
    roomId: isInt,
    pinned: isBoolean,
    pinCount: isInt,
  }),
  "message.reactions": fieldsOf<MessageReactions>({
    messageId: isInt,
    roomId: isInt,
    threadId: nullableInt,
    reactions: arrayOf(reaction),
    boosts: arrayOf(boost),
    updatedAt: isString,
  }),
  "message.removed": fieldsOf<MessageRemoved>({ id: isInt, roomId: isInt, threadId: nullableInt }),
  "message.updated": isMessage,
  "poll.ballot": fieldsOf<PollBallot>({
    pollId: isInt,
    messageId: isInt,
    roomId: isInt,
    threadId: nullableInt,
    myOptionIds: ints,
    asOf: isString,
  }),
  "poll.updated": fieldsOf<PollUpdated>({ roomId: isInt, threadId: nullableInt, poll }),
  presence: fieldsOf<UserPresence>({
    userId: isInt,
    presence: isString,
    statusText: nullableString,
  }),
  "room.files.changed": fieldsOf<RoomFilesChanged>({ roomId: isInt, threadId: isInt }),
  "room_doc.updated": fieldsOf<RoomDocUpdated>({
    roomId: isInt,
    version: isInt,
    body: isString,
    bodyHtml: isString,
    updatedBy: nullOr(isRoomDocAuthor),
    updatedAt: nullableString,
  }),
  "thread_summaries.updated": fieldsOf<ThreadSummariesUpdated>({
    roomId: isInt,
    threadId: isInt,
  }),
  "thread_spin_offs.updated": fieldsOf<ThreadSpinOffsUpdated>({
    roomId: isInt,
    threadId: isInt,
  }),
  "room.read": fieldsOf<RoomRead>(roomOnly),
  "room.unread": fieldsOf<RoomUnread>({
    roomId: isInt,
    messageId: nullableInt,
    mentioned: isBoolean,
    unchanged: optional(isBoolean),
  }),
  "saved.changed": fieldsOf<SavedChanged>({ messageId: isInt, item: nullOr(savedItem) }),
  "scheduled.changed": scheduledMessage,
  "scheduled.removed": fieldsOf<ScheduledMessageRemoved>({ id: isInt, roomId: isInt }),
  "settings.updated": settings,
  "sidebar.category.removed": fieldsOf<RoomCategoryRemoved>({ id: isInt }),
  "sidebar.category.upserted": fieldsOf<RoomCategory>({
    id: isInt,
    name: isString,
    collapsed: isBoolean,
    position: isInt,
  }),
  "sidebar.row.removed": fieldsOf<SidebarRowRemoved>({
    roomId: isInt,
    refreshRoom: optional(isBoolean),
  }),
  "sidebar.row.upserted": sidebarRow,
  "stage.stream.stopped": fieldsOf<StageStreamStopped>(roomOnly),
  "stage.updated": fieldsOf<StageState>({
    roomId: isInt,
    audienceCount: isInt,
    audienceBudget: isInt,
    audienceAvailability: isString,
    members: arrayOf(stageMember),
    live: nullOr(stageStream),
  }),
  "tasks.changed": fieldsOf<TasksChanged>({ ownerId: isInt }),
  "thread.created": thread,
  "thread.github.updated": fieldsOf<ThreadGithubUpdated>({
    roomId: isInt,
    threadId: isInt,
    pullRequestId: isInt,
  }),
  "thread.indicator": fieldsOf<ThreadIndicatorChanged>({
    roomId: isInt,
    parentMessageId: isInt,
    thread: nullOr(threadIndicator),
  }),
  "thread.read": fieldsOf<ThreadRead>({ threadId: isInt, roomId: isInt }),
  "thread.removed": fieldsOf<ThreadRemoved>({ threadId: isInt, roomId: isInt }),
  "thread.unread": fieldsOf<ThreadUnread>({
    threadId: isInt,
    roomId: isInt,
    refreshOnly: isBoolean,
  }),
  "thread.updated": thread,
  typing: fieldsOf<Typing>({ userId: isInt, on: isBoolean }),
  "user.updated": user,
  "workspace.layout.updated": fieldsOf<WorkspaceLayout>({
    categories: arrayOf(workspaceCategory),
    rooms: arrayOf(workspaceRoomPosition),
  }),
  "workspace.styles.updated": fieldsOf<CustomStyles>({ css: nullableString }),
  "workspace.updated": fieldsOf<WorkspaceBranding>({
    name: isString,
    logoUrl: nullableString,
    logoStillUrl: nullableString,
    bannerUrl: nullableString,
    bannerStillUrl: nullableString,
  }),
} as const satisfies { readonly [Type in SyncEvent["type"]]: Guard<PayloadOf<Type>> };

type PayloadOf<Type extends SyncEvent["type"]> = Extract<SyncEvent, { type: Type }>["data"];

/** The cards among `held` this build can read, or `null` when it can read them all. */
function readable(held: readonly unknown[]): MessageCard[] | null {
  const kept = held.filter(isReadableCard);

  return kept.length === held.length ? null : kept;
}

/** A checked message with only the cards this build can read, copied when any is dropped. */
export function withReadableMessageCards(message: MessageDTO): MessageDTO {
  const cards = readable(message.cards);

  return cards === null ? message : { ...message, cards };
}

/**
 * A checked event with only the cards this build can read (see `isReadableCard`): the store reads
 * a card's ids when it applies `message.cards`, so one it can't read must not reach it.
 */
export function withReadableCards(event: SyncEvent): SyncEvent {
  switch (event.type) {
    case "message.cards": {
      const cards = readable(event.data.cards);

      return cards === null ? event : { ...event, data: { ...event.data, cards } };
    }

    case "message.created":
    case "message.updated": {
      const data = withReadableMessageCards(event.data);

      return data === event.data ? event : { ...event, data };
    }

    default:
      return event;
  }
}
