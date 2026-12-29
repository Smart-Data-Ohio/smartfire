/**
 * What the settings screens call: plain promises over the S7 endpoints. A write answers the whole
 * settings page, and the signed-in person (`/me`: name, avatar, DND, out of office, appearance)
 * is reloaded after it so the rest of the app shows the change at once. Failures reject with an
 * `ActionError`; a rejected change carries its field messages in `fields`.
 */

import { Effect } from "effect";
import { personalAppearance } from "../api/appearance.ts";
import { signOut } from "../api/auth-endpoints.ts";
import {
  addEmailAddress,
  emailAddresses,
  removeEmailAddress,
  setPrimaryEmailAddress,
} from "../api/email-address-endpoints.ts";
import { me, sidebar } from "../api/endpoints.ts";
import {
  createMeAgent,
  issueMeAgentToken,
  meAgents as listMeAgents,
  agentTrust,
  setAgentTrust,
  trustPerson,
  agentInvites,
  inviteAgent,
  revokeAgentInvite,
  removeMeAgent,
  revokeMeAgentToken,
  rotateMeAgentToken,
  setMeAgentPaused,
  updateMeAgent,
  updateMeAgentAccess,
} from "../api/me-agent-endpoints.ts";
import {
  createNotificationSound,
  notificationSounds as listNotificationSounds,
  removeNotificationSound,
  selectNotificationSound,
  updateNotificationSound,
} from "../api/notification-sound-endpoints.ts";
import { approveOAuth, denyOAuth, oauthConsent } from "../api/oauth-endpoints.ts";
import {
  accountSettings,
  connectGoogle,
  connectService,
  createPushSubscription,
  disableTwoFactor,
  disconnectService,
  forgetDevices,
  settings as loadSettings,
  newBackupCodes,
  pushPublicKey,
  pushSubscriptions,
  removeAvatar,
  removeBanner,
  removePushSubscription,
  revokeOtherSessions,
  revokeSession,
  sessions,
  setDndAllowance,
  type TokenService,
  testPush,
  updateAppearance,
  updateAvatar,
  updateBanner,
  updateCalls,
  updateNotifications,
  updateProfile,
  updateStatus,
} from "../api/settings-endpoints.ts";
import { completeTour as stampTour } from "../api/tour-endpoints.ts";
import type { AccountSettings } from "../gen/AccountSettings.ts";
import type { ApproveOAuthAuthorization } from "../gen/ApproveOAuthAuthorization.ts";
import type { BackupCodes } from "../gen/BackupCodes.ts";
import type { BotRemoved } from "../gen/BotRemoved.ts";
import type { CreatePersonalAgent } from "../gen/CreatePersonalAgent.ts";
import type { CreatePushSubscription } from "../gen/CreatePushSubscription.ts";
import type { EmailAddressList } from "../gen/EmailAddressList.ts";
import type { EmailAddressRequestResult } from "../gen/EmailAddressRequestResult.ts";
import type { IntegrationChange } from "../gen/IntegrationChange.ts";
import type { NotificationSoundLibrary } from "../gen/NotificationSoundLibrary.ts";
import type { OAuthConsent } from "../gen/OAuthConsent.ts";
import type { OAuthRedirect } from "../gen/OAuthRedirect.ts";
import type { PersonalAgent } from "../gen/PersonalAgent.ts";
import type { PersonalAgentAccess } from "../gen/PersonalAgentAccess.ts";
import type { PersonalAgentCreated } from "../gen/PersonalAgentCreated.ts";
import type { PersonalAgentList } from "../gen/PersonalAgentList.ts";
import type { PersonalCredentialCreated } from "../gen/PersonalCredentialCreated.ts";
import type { PersonalCredentialList } from "../gen/PersonalCredentialList.ts";
import type { PushPublicKey } from "../gen/PushPublicKey.ts";
import type { PushSubscriptionList } from "../gen/PushSubscriptionList.ts";
import type { SessionList } from "../gen/SessionList.ts";
import type { Settings } from "../gen/Settings.ts";
import type { TwoFactorChange } from "../gen/TwoFactorChange.ts";
import type { UpdateAppearance } from "../gen/UpdateAppearance.ts";
import type { UpdateCalls } from "../gen/UpdateCalls.ts";
import type { UpdateNotifications } from "../gen/UpdateNotifications.ts";
import type { UpdatePersonalAgent } from "../gen/UpdatePersonalAgent.ts";
import type { UpdateProfile } from "../gen/UpdateProfile.ts";
import type { UpdateStatus } from "../gen/UpdateStatus.ts";
import {
  accountPreferencesSnapshot,
  appearanceSnapshot,
  applyAccountAppearance,
  type PersonalAppearance,
  showAccountPreferences,
  showAccountTheme,
  type ThemePreference,
} from "../lib/appearance.ts";
import { legacyTokenScope } from "../lib/custom-palette.ts";
import { sameNotificationPolicy } from "../store/notification-preferences.ts";
import { serverNow } from "../store/server-clock.ts";
import type { State } from "../store/state.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import { loadUnreadCount } from "./activity-actions.ts";
import {
  currentPushEndpoint,
  type SignedOutHere,
  signOutWithPushCleanup,
} from "./push-enrollment.ts";
import { runAction } from "./runtime.ts";
import {
  applyNotificationSoundLibraryPlayback,
  applySettingsSnapshot,
  beginSettingsEpoch,
  settingsEpoch,
  settingsViewer,
} from "./settings-snapshot.ts";
import { onResync } from "./signals.ts";

export {
  enablePushNotifications,
  inspectPush,
  type PushEnrollmentOutcome,
  type PushPermission,
  type SignedOutHere,
  unsubscribePushEndpoint,
} from "./push-enrollment.ts";

export { beginSettingsEpoch };

/** Every key of a write body, unchanged (`null`), so a caller names only what it changes. */
const UNCHANGED = {
  profile: {
    name: null,
    emailAddress: null,
    currentPassword: null,
    password: null,
    bio: null,
    githubLogin: null,
    pronouns: null,
    nickname: null,
  },
  appearance: { theme: null, textSize: null, timeZone: null, appearancePreferences: null },
  calls: { voiceMode: null, pushToTalkKey: null },
  notifications: {
    defaultNotificationLevel: null,
    roomNotification: null,
    roomMute: null,
    roomCategoryMute: null,
    workspaceCategoryMute: null,
    dndEnabled: null,
    quietHoursEnabled: null,
    quietHoursStart: null,
    quietHoursEnd: null,
    meetingDndEnabled: null,
    oooNotifyEnabled: null,
    keywordAlerts: null,
    inbox: null,
    messageSound: null,
  },
  status: {
    presenceSetting: null,
    customStatusEmoji: null,
    customStatusText: null,
    customStatusExpiresIn: null,
    clearCustomStatus: null,
    meetingStatusEnabled: null,
    oooCalendarEnabled: null,
    oooPreset: null,
    oooUntilCustom: null,
    oooNote: null,
    clearOoo: null,
  },
} as const satisfies {
  readonly profile: UpdateProfile;
  readonly appearance: UpdateAppearance;
  readonly calls: UpdateCalls;
  readonly notifications: UpdateNotifications;
  readonly status: UpdateStatus;
};

/** Reloads the signed-in person; a failure leaves the store as it was (the next boot fixes it). */
function refreshMe(): void {
  const epoch = settingsEpoch();
  runAction(me()).then(
    (next) => {
      if (settingsEpoch() === epoch) mutations.setMe(next);
    },
    () => undefined,
  );
}

/** Runs a write, then refreshes `/me`. */
async function write<A>(run: Promise<A>): Promise<A> {
  const next = await run;

  refreshMe();

  return next;
}

export type { TokenService };

async function settingsSnapshot(run: () => Promise<Settings>): Promise<Settings> {
  const epoch = settingsEpoch();
  const next = await run();

  if (settingsEpoch() !== epoch) {
    throw new Error("The server restarted while settings were loading. Try again.");
  }

  // Settings screens also replace their local page with the returned snapshot.
  return applySettingsSnapshot(next);
}

function deferred<T>() {
  let settle!: Pick<PromiseWithResolvers<T>, "resolve" | "reject">;

  const promise = new Promise<T>((resolve, reject) => {
    settle = { resolve, reject };
  });

  return { ...settle, promise };
}

// Chime edits share the latest settings response. A deleted sound's pending edit
// must settle separately, even when its replacement fails.
function soundWrites<T>(cancelled?: T) {
  type Pending = {
    readonly run: () => Promise<T>;
    readonly result: ReturnType<typeof deferred<T>>;
    readonly epoch: number;
    readonly key: number | "chime" | undefined;
  };

  const pending: Pending[] = [];
  let running: Promise<void> | null = null;

  const drain = async () => {
    for (let job = pending.shift(); job !== undefined; job = pending.shift()) {
      try {
        if (job.epoch !== settingsEpoch()) throw new Error("Settings changed. Try again.");
        const next = await job.run();

        if (job.epoch !== settingsEpoch()) throw new Error("Settings changed. Try again.");
        job.result.resolve(next);
      } catch (error) {
        job.result.reject(error);
      }
    }

    running = null;
  };

  return {
    enqueue(run: () => Promise<T>, key?: number | "chime") {
      const epoch = settingsEpoch();

      const index =
        key === undefined ? -1 : pending.findIndex((job) => job.key === key && job.epoch === epoch);

      const previous = index < 0 ? undefined : pending.splice(index, 1)[0];

      if (previous !== undefined && cancelled !== undefined) previous.result.resolve(cancelled);

      const result =
        previous !== undefined && cancelled === undefined ? previous.result : deferred<T>();

      pending.push({ run, result, key, epoch });
      running ??= Promise.resolve().then(drain);

      return result.promise;
    },
    async idle() {
      while (running !== null) await running;
    },
  };
}

const libraryWrites = soundWrites<NotificationSoundLibrary | null>(null);

const chimeWrites = soundWrites<Settings>();

type SoundListener = (library: NotificationSoundLibrary, current: boolean) => void;

const soundListeners = new Set<SoundListener>();

const deleting = new Map<
  number,
  { epoch: number; promise: Promise<NotificationSoundLibrary | null> }
>();

function currentRemoval(soundId: number) {
  const entry = deleting.get(soundId);

  return entry?.epoch === settingsEpoch() ? entry.promise : undefined;
}

function checkViewer(epoch: number, viewer: number | undefined) {
  if (settingsEpoch() !== epoch || settingsViewer() !== viewer || store.getState().accountChanged) {
    throw new Error("Settings changed. Try again.");
  }
}

async function saveLibrary(run: () => Promise<NotificationSoundLibrary>, soundId?: number) {
  const epoch = settingsEpoch();
  const viewer = settingsViewer();

  const library = await libraryWrites.enqueue(() => {
    checkViewer(epoch, viewer);

    return run();
  }, soundId);

  if (library === null) return null;

  checkViewer(epoch, viewer);
  const current = applyNotificationSoundLibraryPlayback(library, viewer);

  for (const listener of soundListeners) listener(library, current);

  return library;
}

function addNotificationSound(name: string, signedId: string) {
  return saveLibrary(() => runAction(createNotificationSound({ name, signedId })));
}

function saveNotifications(change: Partial<UpdateNotifications>): Promise<Settings> {
  const save = () =>
    write(
      settingsSnapshot(() =>
        runAction(updateNotifications({ ...UNCHANGED.notifications, ...change })),
      ),
    );

  if (change.messageChimeVolume === undefined) return save();

  return chimeWrites.enqueue(save, Object.keys(change).length === 1 ? "chime" : undefined);
}

export const settings = {
  load: (): Promise<Settings> => settingsSnapshot(() => runAction(loadSettings())),

  connectGoogle: (drive: boolean, signal: AbortSignal) => runAction(connectGoogle(drive), signal),

  updateProfile: async (change: Partial<UpdateProfile>): Promise<Settings> => {
    const body = { ...UNCHANGED.profile, ...change };
    const endpoint = body.password === null ? null : await currentPushEndpoint();

    return write(settingsSnapshot(() => runAction(updateProfile(body, endpoint))));
  },

  setAvatar: (signedId: string): Promise<Settings> =>
    write(settingsSnapshot(() => runAction(updateAvatar(signedId)))),

  removeAvatar: (): Promise<Settings> => write(settingsSnapshot(() => runAction(removeAvatar()))),

  setBanner: (signedId: string): Promise<Settings> =>
    write(settingsSnapshot(() => runAction(updateBanner(signedId)))),

  removeBanner: (): Promise<Settings> => write(settingsSnapshot(() => runAction(removeBanner()))),

  updateAppearance: (change: Partial<UpdateAppearance>): Promise<Settings> =>
    write(
      settingsSnapshot(() => runAction(updateAppearance({ ...UNCHANGED.appearance, ...change }))),
    ),

  updateCalls: (change: Partial<UpdateCalls>): Promise<Settings> =>
    write(settingsSnapshot(() => runAction(updateCalls({ ...UNCHANGED.calls, ...change })))),

  updateNotifications: saveNotifications,

  updateStatus: (change: Partial<UpdateStatus>): Promise<Settings> =>
    write(settingsSnapshot(() => runAction(updateStatus({ ...UNCHANGED.status, ...change })))),

  /** Lets someone's messages through DND (`true`), or stops (`false`). */
  setDndAllowance: (userId: number, allowed: boolean): Promise<Settings> =>
    settingsSnapshot(() => runAction(setDndAllowance(userId, allowed))),

  notificationSounds: async (): Promise<NotificationSoundLibrary> => {
    const epoch = settingsEpoch();
    const viewer = settingsViewer();
    await libraryWrites.idle();
    checkViewer(epoch, viewer);
    const library = await runAction(listNotificationSounds());
    checkViewer(epoch, viewer);

    return library;
  },

  subscribeNotificationSoundLibrary: (listener: SoundListener) => {
    soundListeners.add(listener);

    return () => {
      soundListeners.delete(listener);
    };
  },

  addNotificationSound,

  uploadNotificationSound: async (
    file: File,
    name: string,
    upload: (file: File) => Promise<string>,
  ) => {
    const epoch = settingsEpoch();
    const viewer = settingsViewer();
    const signedId = await upload(file);
    checkViewer(epoch, viewer);

    return addNotificationSound(name, signedId);
  },

  removeNotificationSound: (soundId: number) => {
    const removal = currentRemoval(soundId);

    if (removal !== undefined) return removal;

    const entry = {
      epoch: settingsEpoch(),
      promise: saveLibrary(() => runAction(removeNotificationSound(soundId)), soundId).finally(
        () => {
          if (deleting.get(soundId) === entry) deleting.delete(soundId);
        },
      ),
    };

    deleting.set(soundId, entry);

    return entry.promise;
  },

  setNotificationSoundVolume: (soundId: number, volume: number) =>
    currentRemoval(soundId) !== undefined
      ? Promise.resolve(null)
      : saveLibrary(() => runAction(updateNotificationSound(soundId, volume)), soundId),

  selectNotificationSound: (soundId: number | null) =>
    saveLibrary(() => runAction(selectNotificationSound(soundId))),

  sessions: (): Promise<SessionList> => runAction(sessions()),

  /** The primary address, the linked ones, and whether new ones can be emailed a link. */
  emailAddresses: (): Promise<EmailAddressList> => runAction(emailAddresses()),

  /** Emails a confirmation link to the address; the answer never says whether it's taken. */
  addEmailAddress: (emailAddress: string): Promise<EmailAddressRequestResult> =>
    runAction(addEmailAddress(emailAddress)),

  removeEmailAddress: (id: number): Promise<void> => runAction(removeEmailAddress(id)),

  /** Makes the linked address primary, releases the old primary, and emails it a link to re-link it. */
  setPrimaryEmailAddress: (id: number): Promise<void> => runAction(setPrimaryEmailAddress(id)),

  /** Signs another browser's session out; `signOutHere` is for this one's. */
  revokeSession: async (sessionId: number): Promise<SessionList> =>
    runAction(revokeSession(sessionId, await currentPushEndpoint())),

  /**
   * Signs this browser out and drops its push subscription with it, on the server and then in
   * the browser. Rejects, changing nothing locally, when the server keeps the session.
   */
  signOutHere: (): Promise<SignedOutHere> =>
    signOutWithPushCleanup((endpoint) =>
      runAction(signOut({ pushSubscriptionEndpoint: endpoint })),
    ),

  revokeOtherSessions: async (): Promise<SessionList> =>
    runAction(revokeOtherSessions(await currentPushEndpoint())),

  pushSubscriptions: (expectedUserId?: number): Promise<PushSubscriptionList> =>
    runAction(pushSubscriptions(expectedUserId)),

  pushPublicKey: (): Promise<PushPublicKey> => runAction(pushPublicKey()),

  createPushSubscription: (body: CreatePushSubscription): Promise<PushSubscriptionList> =>
    runAction(createPushSubscription(body)),

  removePushSubscription: (subscriptionId: number): Promise<PushSubscriptionList> =>
    runAction(removePushSubscription(subscriptionId)),

  /** Sends that device a test notification. */
  testPush: (subscriptionId: number): Promise<void> => runAction(testPush(subscriptionId)),

  /** Connects GitHub or Fizzy with a personal access token. */
  connect: (service: TokenService, accessToken: string): Promise<IntegrationChange> =>
    write(runAction(connectService(service, accessToken))),

  /**
   * Disconnects GitHub, Fizzy or Google Calendar (dropping Google can end a calendar out of
   * office, so `/me` is reloaded after each change).
   */
  disconnect: (service: TokenService | "google"): Promise<IntegrationChange> =>
    write(runAction(disconnectService(service))),

  /** The rooms you're in, two-step sign-in and the sign-in link. */
  account: (): Promise<AccountSettings> => runAction(accountSettings()),

  /** New backup codes, confirmed with a code or password (empty after "Confirm with Google"). */
  newBackupCodes: (reauth: string): Promise<BackupCodes> => runAction(newBackupCodes(reauth)),

  /** Turns two-step sign-in off. */
  disableTwoFactor: (reauth: string): Promise<TwoFactorChange> =>
    runAction(disableTwoFactor(reauth)),

  /** Forgets one remembered browser, or every one with `null`. */
  forgetDevices: (deviceId: number | null, reauth: string): Promise<TwoFactorChange> =>
    runAction(forgetDevices(deviceId, reauth)),
};

/**
 * Records the product tour as done, skipped or finished: `/me` says so at once, so it won't start
 * by itself again, and classic's stamp goes out. Best effort, as classic's is: if the stamp fails,
 * the next page load offers the tour again.
 */
export function completeTour(): void {
  const me = store.getState().me;

  if (me !== null && !me.preferences.tourCompleted) {
    mutations.setMe({ ...me, preferences: { ...me.preferences, tourCompleted: true } });
  }

  runAction(stampTour()).catch(() => undefined);
}

/** The account's theme and size as the store knows them: `/me` once loaded, else boot. */
function accountOf(state: State) {
  return state.me?.preferences ?? state.boot ?? null;
}

/**
 * Keeps the account's theme and text size on screen as boot and `/me` report them (every settings
 * save reloads `/me`, so a save on another tab or device shows on the next one). Returns the
 * unsubscribe.
 */
export function followAccountAppearance(): () => void {
  let last = accountOf(store.getState());

  if (last !== null) {
    applyAccountAppearance(last);
  }

  return store.subscribe((state) => {
    const account = accountOf(state);

    if (account === null || account === last) {
      return;
    }

    last = account;
    applyAccountAppearance(account);
  });
}

/**
 * Saves `theme` as the account's theme, showing it at once; a refusal puts the previous one back
 * and rejects with the reason.
 */
export async function saveAccountTheme(theme: ThemePreference): Promise<void> {
  const before = appearanceSnapshot().accountTheme;
  const epoch = settingsEpoch();

  showAccountTheme(theme);

  try {
    await settings.updateAppearance({ theme });
  } catch (error) {
    if (settingsEpoch() === epoch) showAccountTheme(before);
    throw error;
  }
}

let personalSave: Promise<void> = Promise.resolve();

/** Serializes partial choices so rapid saves retain the other fields and custom tokens. */
export function saveAccountPersonalAppearance(change: {
  readonly [Key in keyof Omit<PersonalAppearance, "version">]?: PersonalAppearance[Key] | null;
}): Promise<void> {
  const save = personalSave.then(async () => {
    const before = accountPreferencesSnapshot();
    const epoch = settingsEpoch();
    const known = personalAppearance(before);

    if (before !== null && known === null)
      throw new Error("This appearance version needs a newer Smartfire client.");

    const migratingLegacy =
      known?.tokens !== undefined &&
      change.tokens === undefined &&
      (change.lightTokens !== undefined || change.darkTokens !== undefined);

    let migratedBase: Partial<PersonalAppearance> = known ?? {};

    if (migratingLegacy && known?.tokens !== undefined) {
      const { tokens: legacy, ...withoutLegacy } = known;
      const scope = legacyTokenScope(legacy);

      migratedBase = withoutLegacy;

      if ((scope === "light" || scope === "both") && change.lightTokens === undefined) {
        migratedBase = {
          ...migratedBase,
          lightTokens: { ...legacy, ...withoutLegacy.lightTokens },
        };
      }

      if ((scope === "dark" || scope === "both") && change.darkTokens === undefined) {
        migratedBase = {
          ...migratedBase,
          darkTokens: { ...legacy, ...withoutLegacy.darkTokens },
        };
      }
    }

    const fields = { ...migratedBase, version: 1, ...change };

    const preferences = Object.fromEntries(
      Object.entries(fields).filter(([, value]) => value !== null && value !== undefined),
    );

    const visual =
      change.palette !== undefined ||
      change.font !== undefined ||
      change.density !== undefined ||
      change.motion !== undefined ||
      change.tokens !== undefined ||
      change.lightTokens !== undefined ||
      change.darkTokens !== undefined;

    showAccountPreferences(preferences, visual);

    try {
      await settings.updateAppearance({ appearancePreferences: { ...change } });
    } catch (error) {
      if (settingsEpoch() === epoch && accountPreferencesSnapshot() === preferences) {
        showAccountPreferences(before, visual);
      }

      throw error;
    }
  });

  personalSave = save.catch(() => undefined);

  return save;
}

/** Refreshes missed preferences and schedules the next mute expiry. */
export function followNotificationPreferences(): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let viewerId = store.getState().me?.user.id;
  // The settings revision the viewer's boot read saw: preferences at it are what the boot's
  // sidebar counted.
  let bootRevision = store.getState().me?.preferences.settingsRevision;
  let held = store.getState().sidebar.notificationPreferences;
  let heldClock = store.getState().sidebar.serverClock;

  const refreshSidebar = () => {
    const clock = sidebarRowClock();
    const generation = store.getState().activity.generation;
    void runAction(loadUnreadCount(generation)).catch(() => undefined);
    void runAction(sidebar()).then(
      (next) => mutations.loadSidebar(next, clock),
      () => undefined,
    );
  };

  const refresh = () => {
    if (store.getState().me !== null) {
      void settings.load().catch(() => undefined);
    }
  };

  const schedule = () => {
    clearTimeout(timer);
    const { serverClock, notificationClock = 0 } = store.getState().sidebar;
    // Deadlines the clock already reached (a timer's own) are past.
    const now = Math.max(serverNow(serverClock), notificationClock);

    const ends = [
      ...Object.values(held?.roomMuteUntil ?? {}),
      ...Object.values(held?.roomCategoryMuteUntil ?? {}),
      ...Object.values(held?.workspaceCategoryMuteUntil ?? {}),
    ]
      .flatMap((until) => (until === null ? [] : [Date.parse(until)]))
      .filter((end) => end > now);

    if (ends.length === 0) return;
    const next = Math.min(...ends);
    timer = setTimeout(
      () => {
        // A timer can fire a fraction of a millisecond early: the mute it was set for has ended.
        mutations.tickNotificationClock(next);
        refreshSidebar();
        schedule();
      },
      Math.min(next - now, 2_147_483_647),
    );
  };

  const unsubscribe = store.subscribe((state) => {
    const currentId = state.me?.user.id;

    if (currentId !== viewerId) {
      viewerId = currentId;
      bootRevision = state.me?.preferences.settingsRevision;
      refresh();
    }

    // An unchanged reread keeps the held object (`setNotificationPreferences`), so a tab focus or
    // resync that changed nothing reads no sidebar. The first preferences change nothing the
    // boot's own sidebar read (landed or on its way) didn't already count, unless settings moved
    // past the revision the boot saw (a mute before the first settings read answered).
    if (state.sidebar.notificationPreferences !== held) {
      const counted =
        held === undefined &&
        bootRevision !== undefined &&
        state.me?.preferences.settingsRevision === bootRevision &&
        (state.sidebar.status === "loading" || state.sidebar.status === "ready");

      const next = state.sidebar.notificationPreferences;

      const policyChanged =
        held === undefined || next === undefined || !sameNotificationPolicy(held, next);

      held = next;
      heldClock = state.sidebar.serverClock;
      schedule();

      if (!counted && policyChanged) {
        refreshSidebar();
      }
    } else if (state.sidebar.serverClock !== heldClock) {
      // A new server time sample moves when the held mutes end.
      heldClock = state.sidebar.serverClock;
      schedule();
    }
  });

  const visible = () => {
    if (document.visibilityState === "visible") {
      mutations.tickNotificationClock();
      refresh();
    }
  };

  const unsubscribeResync = onResync((topics) => {
    if (topics.includes("user")) refresh();
  });

  refresh();
  schedule();
  document.addEventListener("visibilitychange", visible);

  return () => {
    unsubscribe();
    unsubscribeResync();
    clearTimeout(timer);
    document.removeEventListener("visibilitychange", visible);
  };
}

/**
 * How long an agent's edit waits for its answer. The edit dialog stays open while a save is out,
 * so an unanswered one must end: it then fails with `SaveUnconfirmed`, since it may have landed.
 */
export const AGENT_SAVE_TIMEOUT = "15 seconds";

/** The tag of an agent edit that got no answer in time. */
export const SAVE_UNCONFIRMED = "SaveUnconfirmed";

const bounded = <A, E extends { readonly _tag: string; readonly message: string }, R>(
  effect: Effect.Effect<A, E, R>,
) =>
  effect.pipe(
    Effect.timeoutOrElse({
      duration: AGENT_SAVE_TIMEOUT,
      orElse: () =>
        Effect.fail({
          _tag: SAVE_UNCONFIRMED,
          message: "Couldn't confirm the save. Check the agent and try again.",
        }),
    }),
  );

/**
 * Settings → Agents: plain promises over `/api/v1/me/agents`. Creating an agent, issuing a token
 * and rotating one may wait on the password confirmation: closing it rejects with
 * `ConfirmationCancelled`, leaving for Google with `SudoRequired` (these writes carry a secret,
 * so they aren't kept). A refused change rejects with `Validation` and its `fields`.
 */
export const meAgents = {
  trust: () => runAction(agentTrust()),
  setMode: (mode: Parameters<typeof setAgentTrust>[0]) => runAction(setAgentTrust(mode)),
  trustPerson: (userId: number, trusted: boolean) => runAction(trustPerson(userId, trusted)),
  invites: () => runAction(agentInvites()),
  invite: (input: Parameters<typeof inviteAgent>[0]) => runAction(inviteAgent(input)),
  revokeInvite: (id: number) => runAction(revokeAgentInvite(id)),
  list: (): Promise<PersonalAgentList> => runAction(listMeAgents()),

  create: (body: CreatePersonalAgent): Promise<PersonalAgentCreated> =>
    runAction(createMeAgent(body)),

  /** Bounded by `AGENT_SAVE_TIMEOUT`, as is `setAccess`. */
  update: (agentId: number, change: Partial<UpdatePersonalAgent>): Promise<PersonalAgent> =>
    runAction(
      bounded(
        updateMeAgent(agentId, {
          wakePolicy: null,
          name: null,
          iconName: null,
          avatar: null,
          botAvatar: null,
          provider: null,
          runtime: null,
          description: null,
          ...change,
        }),
      ),
    ),

  setAccess: (agentId: number, access: PersonalAgentAccess): Promise<PersonalAgent> =>
    runAction(bounded(updateMeAgentAccess(agentId, access))),

  /** Pause or resume it: bounded like `update`, since a lost answer may still have landed. */
  setPaused: (agentId: number, paused: boolean): Promise<PersonalAgent> =>
    runAction(bounded(setMeAgentPaused(agentId, paused))),

  /** Answers with the agent's bot user id (`BotRemoved.id`), not `agentId`. */
  remove: (agentId: number): Promise<BotRemoved> => runAction(removeMeAgent(agentId)),

  issueToken: (
    agentId: number,
    name: string,
    expiresAt: string | null,
  ): Promise<PersonalCredentialCreated> =>
    runAction(issueMeAgentToken(agentId, { name, expiresAt })),

  rotateToken: (
    agentId: number,
    credentialId: number,
    expiresAt: string | null,
  ): Promise<PersonalCredentialCreated> =>
    runAction(rotateMeAgentToken(agentId, credentialId, { name: null, expiresAt })),

  revokeToken: (agentId: number, credentialId: number): Promise<PersonalCredentialList> =>
    runAction(revokeMeAgentToken(agentId, credentialId)),
};

/**
 * The approval page for an app connecting as a personal agent (`/api/v1/oauth/authorizations/*`).
 * Approving may wait on the password confirmation: closing it rejects with
 * `ConfirmationCancelled`, leaving for Google with `SudoRequired` (the answer carries a code, so
 * the write isn't kept). A request that expired, was answered or isn't yours rejects with
 * `NotFound`.
 */
export const oauth = {
  consent: (publicId: string): Promise<OAuthConsent> => runAction(oauthConsent(publicId)),

  approve: (publicId: string, body: ApproveOAuthAuthorization): Promise<OAuthRedirect> =>
    runAction(approveOAuth(publicId, body)),

  deny: (publicId: string): Promise<OAuthRedirect> => runAction(denyOAuth(publicId)),
};
