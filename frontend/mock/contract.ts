/**
 * Guards for the replies the mock's contract tests check: each covers every top-level field of
 * its generated type (`tsc` fails when one is missing or retyped) and the elements of its lists,
 * so a mock that answers `{}` or a page without its rows fails the test.
 */
import {
  arrayOf,
  fieldsOf,
  type Guard,
  isBoolean,
  isInt,
  isString,
  literal,
  nullOr,
  optional,
} from "../src/api/json.ts";
import type { AfkPolicy } from "../src/gen/AfkPolicy.ts";
import type { AuditLogEntry } from "../src/gen/AuditLogEntry.ts";
import type { AuditLogFilters } from "../src/gen/AuditLogFilters.ts";
import type { AuditLogPage } from "../src/gen/AuditLogPage.ts";
import type { ConversationName } from "../src/gen/ConversationName.ts";
import type { DeliveryHealth } from "../src/gen/DeliveryHealth.ts";
import type { EmailHealth } from "../src/gen/EmailHealth.ts";
import type { FavoriteList } from "../src/gen/FavoriteList.ts";
import type { FizzyHealth } from "../src/gen/FizzyHealth.ts";
import type { GithubHealth } from "../src/gen/GithubHealth.ts";
import type { GoogleHealth } from "../src/gen/GoogleHealth.ts";
import type { HealthIssue } from "../src/gen/HealthIssue.ts";
import type { IntegrationChange } from "../src/gen/IntegrationChange.ts";
import type { IntegrationsHealth } from "../src/gen/IntegrationsHealth.ts";
import type { InvolvementChange } from "../src/gen/InvolvementChange.ts";
import type { PeoplePage } from "../src/gen/PeoplePage.ts";
import type { Person } from "../src/gen/Person.ts";
import type { PushChannelExpiry } from "../src/gen/PushChannelExpiry.ts";
import type { PushPublicKey } from "../src/gen/PushPublicKey.ts";
import type { PushSubscriptionInfo } from "../src/gen/PushSubscriptionInfo.ts";
import type { PushSubscriptionList } from "../src/gen/PushSubscriptionList.ts";
import type { RecentSearch } from "../src/gen/RecentSearch.ts";
import type { RecentSearchList } from "../src/gen/RecentSearchList.ts";
import type { RoomCategoryList } from "../src/gen/RoomCategoryList.ts";
import type { SearchChip } from "../src/gen/SearchChip.ts";
import type { SearchResults } from "../src/gen/SearchResults.ts";
import type { SearchSection } from "../src/gen/SearchSection.ts";
import type { SearchSectionRow } from "../src/gen/SearchSectionRow.ts";
import type { SessionInfo } from "../src/gen/SessionInfo.ts";
import type { SessionList } from "../src/gen/SessionList.ts";
import type { Sidebar } from "../src/gen/Sidebar.ts";
import type { Workspace } from "../src/gen/Workspace.ts";
import type { WorkspaceIcon } from "../src/gen/WorkspaceIcon.ts";
import type { WorkspaceIconList } from "../src/gen/WorkspaceIconList.ts";
import { integrationSettings, membership, payloads } from "../src/sync/payloads.ts";
import type { Json } from "./json.ts";

const nullableString = nullOr(isString);

const ints = arrayOf(isInt);

const strings = arrayOf(isString);

const nullableInt = nullOr(isInt);

const issues = arrayOf(fieldsOf<HealthIssue>({ subject: isString, detail: isString }));

const afkPolicy = fieldsOf<AfkPolicy>({ roomId: nullableInt, timeoutMinutes: isInt });

export const isUser = payloads["user.updated"];

export const isMessage = payloads["message.created"];

export const isSettings = payloads["settings.updated"];

export const isCustomStyles = payloads["workspace.styles.updated"];

export const isRoomCategory = payloads["sidebar.category.upserted"];

export const isSidebarRow = payloads["sidebar.row.upserted"];

export const isWorkspace = fieldsOf<Workspace>({
  afkPolicy,
  name: isString,
  logoUrl: isString,
  logoStillUrl: nullableString,
  bannerUrl: nullableString,
  bannerStillUrl: nullableString,
  inviteSplashUrl: nullableString,
  logoAttached: isBoolean,
  joinUrl: isString,
  canAdminister: isBoolean,
  restrictRoomCreationToAdministrators: isBoolean,
  uploadLimitBytes: isInt,
  stageAudienceBudget: isInt,
  memberAgentsEnabled: isBoolean,
  memberAgentLimit: isInt,
  agentPingTrustDefault: literal(["everyone", "trusted"]),
  version: isString,
  description: isString,
  agentGuidelines: isString,
  vanitySlug: nullableString,
  vanityUrl: nullableString,
  defaultSummaryAgentId: nullableInt,
  storageMaxFileBytes: isInt,
  storageQuotaBytes: isInt,
});

const person = fieldsOf<Person>({
  id: isInt,
  name: isString,
  avatarUrl: isString,
  role: isString,
  banned: isBoolean,
  you: isBoolean,
  twoFactorEnabled: isBoolean,
  emailAddress: nullableString,
  googleIdentityEmail: nullableString,
  offerGoogleEmailLink: isBoolean,
});

export const isPeoplePage = fieldsOf<PeoplePage>({
  people: arrayOf(person),
  nextPage: nullableString,
});

const workspaceIcon = fieldsOf<WorkspaceIcon>({
  id: isInt,
  name: isString,
  title: isString,
  creatorName: isString,
  imageUrl: isString,
  animated: isBoolean,
  stillUrl: isString,
});

export const isWorkspaceIconList = fieldsOf<WorkspaceIconList>({
  icons: arrayOf(workspaceIcon),
  animatedLimit: isInt,
  animatedUsage: isInt,
});

const auditLogEntry = fieldsOf<AuditLogEntry>({
  id: isInt,
  createdAt: isString,
  action: isString,
  actor: nullableString,
  target: nullableString,
  targetType: nullableString,
  changes: isString,
  ipAddress: nullableString,
});

export const isAuditLogPage = fieldsOf<AuditLogPage>({
  filters: fieldsOf<AuditLogFilters>({
    actor: nullableString,
    action: nullableString,
    targetType: nullableString,
    from: nullableString,
    to: nullableString,
  }),
  entries: arrayOf(auditLogEntry),
  nextPage: nullableString,
  actions: strings,
  targetTypes: strings,
  exportUrl: isString,
  exportTruncated: isBoolean,
  exportLimit: isInt,
  timeZone: isString,
});

export const isIntegrationsHealth = fieldsOf<IntegrationsHealth>({
  github: fieldsOf<GithubHealth>({
    workspaceToken: isBoolean,
    appConfigured: isBoolean,
    webhookSecret: isBoolean,
    connected: isInt,
    appTokens: isInt,
    deliveries24h: isInt,
    disconnected: issues,
    lastErrors: issues,
    fetchErrors: issues,
  }),
  google: fieldsOf<GoogleHealth>({
    configured: isBoolean,
    connected: isInt,
    pushEnabled: isBoolean,
    pushChannels: isInt,
    disconnected: issues,
    entryErrors: issues,
    expiring: arrayOf(
      fieldsOf<PushChannelExpiry>({
        userId: isInt,
        expiresAt: nullableString,
        error: nullableString,
      }),
    ),
  }),
  fizzy: fieldsOf<FizzyHealth>({ configured: isBoolean, note: nullableString }),
  agentDelivery: fieldsOf<DeliveryHealth>({
    pending: isInt,
    failed24h: isInt,
    recentErrors: issues,
  }),
  email: fieldsOf<EmailHealth>({ enabled: isBoolean, roomsWithAddresses: isInt }),
});

const sessionInfo = fieldsOf<SessionInfo>({
  id: isInt,
  current: isBoolean,
  description: isString,
  ipAddress: nullableString,
  lastActiveAt: isString,
  createdAt: isString,
});

export const isSessionList = fieldsOf<SessionList>({
  sessions: arrayOf(sessionInfo),
  notice: nullableString,
});

const pushSubscription = fieldsOf<PushSubscriptionInfo>({
  id: isInt,
  endpoint: isString,
  browser: isString,
  version: isString,
  platform: isString,
});

export const isPushSubscriptionList = fieldsOf<PushSubscriptionList>({
  pushSubscriptions: arrayOf(pushSubscription),
});

export const isPushPublicKey = fieldsOf<PushPublicKey>({ publicKey: nullableString });

export const isIntegrationChange = fieldsOf<IntegrationChange>({
  integrations: integrationSettings,
  notice: isString,
});

export const isRoomCategoryList = fieldsOf<RoomCategoryList>({
  categories: arrayOf(isRoomCategory),
});

export const isFavoriteList = fieldsOf<FavoriteList>({ rows: arrayOf(isSidebarRow) });

export const isInvolvementChange = fieldsOf<InvolvementChange>({
  membership,
  settings: isSettings,
});

export const isSidebar = fieldsOf<Sidebar>({
  rows: arrayOf(isSidebarRow),
  categories: arrayOf(isRoomCategory),
  users: arrayOf(isUser),
  directPlaceholderUserIds: ints,
  noteToSelfRoomId: optional(isInt),
  canCreateRooms: isBoolean,
  workspaceLayout: payloads["workspace.layout.updated"],
});

const searchChip = fieldsOf<SearchChip>({
  operator: isString,
  value: isString,
  token: isString,
  label: isString,
  removeQuery: isString,
});

const conversationName = fieldsOf<ConversationName>({
  roomId: isInt,
  threadId: nullOr(isInt),
  roomKind: isString,
  roomName: isString,
  roomIconName: nullableString,
  threadName: nullableString,
});

const searchSectionRow = fieldsOf<SearchSectionRow>({
  id: isInt,
  roomId: isInt,
  roomKind: isString,
  title: isString,
  time: isString,
  cancelled: isBoolean,
});

const searchSection = fieldsOf<SearchSection>({
  kind: literal(["events"]),
  rows: arrayOf(searchSectionRow),
});

export const isSearchResults = fieldsOf<SearchResults>({
  query: isString,
  chips: arrayOf(searchChip),
  messages: arrayOf(isMessage),
  users: arrayOf(isUser),
  conversations: arrayOf(conversationName),
  nextCursor: nullableString,
  sections: arrayOf(searchSection),
});

const recentSearch = fieldsOf<RecentSearch>({ id: isInt, query: isString, searchedAt: isString });

export const isRecentSearchList = fieldsOf<RecentSearchList>({ searches: arrayOf(recentSearch) });

/** Narrows `value` to `T`, failing the test with the value when `guard` rejects it. */
export function expectWire<T>(guard: Guard<T>, value: Json, what: string): T {
  if (!guard(value)) {
    throw new Error(`${what} doesn't match its wire type: ${JSON.stringify(value)}`);
  }

  return value;
}
