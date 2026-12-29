/**
 * The viewer's settings (S7): the classic profile page's sections, sessions and push
 * subscriptions, kept per world so `reset()` starts them over. DND exceptions live in their own
 * set, apart from the stars, as the server keeps them in their own table.
 */

import type { CreatePushSubscription } from "../../src/gen/CreatePushSubscription.ts";
import type { IntegrationSettings } from "../../src/gen/IntegrationSettings.ts";
import type { NotificationLevel } from "../../src/gen/NotificationLevel.ts";
import type { NotificationSound } from "../../src/gen/NotificationSound.ts";
import type { NotificationSoundLibrary } from "../../src/gen/NotificationSoundLibrary.ts";
import type { PushPublicKey } from "../../src/gen/PushPublicKey.ts";
import type { PushSubscriptionList } from "../../src/gen/PushSubscriptionList.ts";
import type { SessionInfo } from "../../src/gen/SessionInfo.ts";
import type { SessionList } from "../../src/gen/SessionList.ts";
import type { Settings } from "../../src/gen/Settings.ts";
import type { StatusExpiry } from "../../src/gen/StatusExpiry.ts";
import type { TextSize } from "../../src/gen/TextSize.ts";
import type { Theme } from "../../src/gen/Theme.ts";
import { legacyTokenScope } from "../../src/lib/custom-palette.ts";
import { noContent, notFound, ok, plainError, refused, validation } from "../http.ts";
import {
  booleanField,
  field,
  intField,
  isBoolean,
  isRecord,
  type Json,
  parseJson,
  stringArrayField,
  stringField,
} from "../json.ts";
import { uploadedAudio } from "../s5/soundboard.ts";
import {
  inSidebar,
  type RoomRecord,
  rowTimestamp,
  timestamp,
  VIEWER_ID,
  type World,
} from "../seed.ts";
import { VIEWER_TIME_ZONE } from "./composer.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";
import type { PrimaryAddress } from "./email-addresses.ts";
import { checkProfileImage, type ProfileImage } from "./profile-image.ts";
import { attachmentOf, type Uploads } from "./uploads.ts";

const MINUTE_MS = 60_000;

const HOUR_MS = 60 * MINUTE_MS;

const DAY_MS = 24 * HOUR_MS;

function tokenRecord(value: Json | undefined): Record<string, string> | null {
  if (!isRecord(value)) return null;

  const tokens: Record<string, string> = {};

  for (const [key, entry] of Object.entries(value)) {
    if (String(entry) === entry) tokens[key] = entry;
  }

  return tokens;
}

function mergeAppearance(previous: Json, patch: Json | undefined): Json {
  if (!isRecord(patch)) return previous;

  const next = { ...(isRecord(previous) ? previous : { version: 1 }) };
  const effectiveVersion = Object.hasOwn(patch, "version") ? patch.version : next.version;

  const migratingLegacy =
    effectiveVersion === 1 &&
    !Object.hasOwn(patch, "tokens") &&
    (Object.hasOwn(patch, "lightTokens") || Object.hasOwn(patch, "darkTokens"));

  if (migratingLegacy && isRecord(next.tokens)) {
    const legacy = tokenRecord(next.tokens);

    delete next.tokens;

    if (legacy !== null && Object.keys(legacy).length > 0) {
      const scope = legacyTokenScope(legacy);

      if ((scope === "light" || scope === "both") && !Object.hasOwn(patch, "lightTokens")) {
        next.lightTokens = { ...legacy, ...tokenRecord(next.lightTokens) };
      }

      if ((scope === "dark" || scope === "both") && !Object.hasOwn(patch, "darkTokens")) {
        next.darkTokens = { ...legacy, ...tokenRecord(next.darkTokens) };
      }
    }
  }

  for (const [key, value] of Object.entries(patch)) {
    if (value === null && key !== "version") delete next[key];
    else next[key] = value;
  }

  return next;
}

/** The viewer's password in the mock, for the email change check. */
export const MOCK_PASSWORD = "secret123456";

/** A public P-256 test key; the mock never sends real push notifications. */
export const MOCK_PUSH_PUBLIC_KEY =
  "BEYXTBB5_jNhNzXDmx5KEU55Vbbd-u--Lk9rM5OFQvUkPIBwZJ9QzAq0zdEzFw6yTV8cTriz_qYBVicY02_VxTQ=";

/** The time zone choices the mock offers (the server lists every zone). */
const TIME_ZONES = [
  { label: "(GMT-08:00) Pacific Time (US & Canada)", value: "America/Los_Angeles" },
  { label: "(GMT-05:00) Eastern Time (US & Canada)", value: "America/New_York" },
  { label: "(GMT+00:00) London", value: "Europe/London" },
  { label: "(GMT+01:00) Berlin", value: "Europe/Berlin" },
  { label: "(GMT+09:00) Tokyo", value: "Asia/Tokyo" },
];

const INBOX = [
  {
    key: "mentions",
    label: "Mentions",
    description: "When someone mentions you or a group you belong to.",
  },
  {
    key: "github_review_requests",
    label: "GitHub review requests",
    description: "When someone asks you to review a pull request.",
  },
];

/** How long each "Clear after" choice lasts (the mock's "today" is eight hours). */
const EXPIRY_MS = new Map<StatusExpiry, number | null>([
  ["minutes_30", 30 * MINUTE_MS],
  ["hour_1", HOUR_MS],
  ["hours_4", 4 * HOUR_MS],
  ["today", 8 * HOUR_MS],
  ["week", 7 * DAY_MS],
  ["never", null],
]);

/** What the mock keeps beyond the world's users and stars. */
interface State {
  settings: Settings;
  library: Omit<NotificationSoundLibrary, "revision" | "evaluatedAt">;
  nextSoundId: number;
  sessions: SessionInfo[];
  push: PushSubscriptionList;
  pushKeys: Map<number, CreatePushSubscription>;
}

function evaluationTime(now: number) {
  return new Date(now).toISOString().replace("Z", "000000Z");
}

function initialState(world: World, now: number): State {
  const viewer = world.users.get(VIEWER_ID);

  return {
    settings: {
      revision: 0,
      evaluatedAt: evaluationTime(now),
      profile: {
        userId: VIEWER_ID,
        name: viewer?.accountName ?? "You",
        emailAddress: "riel@smartdata.example",
        bio: viewer?.bio ?? null,
        avatarUrl: viewer?.avatarUrl ?? "/avatar.svg",
        avatarAttached: false,
        hasPassword: true,
        githubLogin: "riel",
        githubVerified: false,
        bot: false,
        pronouns: viewer?.pronouns ?? null,
        nickname: null,
        bannerUrl: viewer?.bannerUrl ?? null,
        bannerStillUrl: viewer?.bannerStillUrl ?? null,
      },
      appearance: {
        theme: "system",
        textSize: "default",
        timeZone: VIEWER_TIME_ZONE,
        timeZones: TIME_ZONES,
        appearancePreferences: null,
      },
      notifications: {
        defaultNotificationLevel: "everything",
        roomNotificationLevels: {},
        roomMuteUntil: {},
        roomCategoryMuteUntil: {},
        workspaceCategoryMuteUntil: {},
        dndEnabled: false,
        quietHoursEnabled: false,
        quietHoursStart: "22:00",
        quietHoursEnd: "07:00",
        meetingDndEnabled: false,
        oooNotifyEnabled: true,
        allowedPeople: [],
        keywordAlerts: ["deploy freeze"],
        inbox: INBOX.map((entry) => ({ ...entry, enabled: true })),
        messageSound: true,
        messageSoundUrl: null,
        messageSoundVolume: 100,
        messageChimeVolume: 100,
      },
      status: {
        presenceSetting: "auto",
        customStatusEmoji: null,
        customStatusText: null,
        customStatusExpiresAt: null,
        meetingStatusEnabled: true,
        oooCalendarEnabled: false,
        oooUntil: null,
        oooManual: false,
        oooNote: null,
        calendarError: null,
      },
      calls: { voiceMode: "voice_activity", pushToTalkKey: "`" },
      summary: { summaryAgentId: null, summaryPrompt: "", maxPromptChars: 2000 },
      integrations: {
        google: {
          signInConfigured: true,
          identityEmail: null,
          calendarConfigured: true,
          connected: true,
          calendar: true,
          drive: false,
          email: "riel@smartdata.example",
        },
        github: { state: "connected", name: "riel", workspace: null, appToken: false },
        githubAppConfigured: true,
        fizzy: { state: "missing" },
        managePath: "/users/me/profile",
        slackImportPath: "/slack/imports",
      },
    },
    library: { sounds: [], selectedId: null, capacity: 20 },
    nextSoundId: 1,
    sessions: [
      {
        id: 3,
        current: true,
        description: "Firefox on Linux",
        ipAddress: "203.0.113.9",
        lastActiveAt: timestamp(now - MINUTE_MS),
        createdAt: timestamp(now - 5 * DAY_MS),
      },
      {
        id: 2,
        current: false,
        description: "Safari on iPhone",
        ipAddress: "198.51.100.4",
        lastActiveAt: timestamp(now - 3 * HOUR_MS),
        createdAt: timestamp(now - 20 * DAY_MS),
      },
      {
        id: 1,
        current: false,
        description: "Chrome on macOS",
        ipAddress: null,
        lastActiveAt: timestamp(now - 2 * DAY_MS),
        createdAt: timestamp(now - 40 * DAY_MS),
      },
    ],
    push: {
      pushSubscriptions: [
        {
          id: 4,
          endpoint: "https://updates.push.services.mozilla.com/wpush/v2/gAAAAABmock",
          browser: "Firefox",
          version: "143",
          platform: "Linux",
        },
        {
          id: 5,
          endpoint: "https://web.push.apple.com/QmockiPhone",
          browser: "Safari",
          version: "26",
          platform: "iOS",
        },
      ],
    },
    pushKeys: new Map(),
  };
}

/** The settings module. */
export interface SettingsModule {
  readonly routes: readonly Route[];
  readonly revision: () => number;
  /** The viewer's saved theme and text size, which boot and `/me` carry. */
  readonly appearance: () => {
    readonly theme: Theme;
    readonly textSize: TextSize;
    readonly appearancePreferences: Json;
  };
  readonly explicitRoomNotification: (roomId: number, changed: boolean) => Settings;
  /** Whether a room is muted directly or via its effective personal/shared category. */
  readonly isRoomMuted: (record: RoomRecord) => boolean;
  /** The viewer's primary email address, which linked addresses can replace. */
  readonly primaryAddress: PrimaryAddress;
  /** Makes the viewer someone who signs in with Google alone (`/__mock/no-password`). */
  readonly dropPassword: () => void;
}

/** A value of `body[key]` when the key is present and not null. */
function given(body: Json | undefined, key: string): Json | undefined {
  const value = field(body, key);

  return value === null ? undefined : value;
}

/** A text setting after a write: unchanged for `null`, cleared for "", else the new value. */
function changedTo(next: string | null, held: string | null): string | null {
  if (next === null) return held;

  return next === "" ? null : next;
}

function identityText(
  body: Json | undefined,
  field: string,
  limit: number,
  held: string | null,
): string | null {
  const value = stringField(body, field);

  if (value === null) return held;

  if (/\p{Cc}/u.test(value)) throw validation(field, "must not contain control characters");

  const trimmed = value.trim();

  if ([...trimmed].length > limit)
    throw validation(field, `is too long (maximum is ${limit} characters)`);

  return trimmed === "" ? null : trimmed;
}

/** `sessions#revoke_others`'s notice. */
function signedOutNotice(count: number): string {
  if (count === 0) return "No other sessions to sign out.";

  if (count === 1) return "Signed out 1 other session.";

  return `Signed out ${count} other sessions.`;
}

/** Creates the settings module. */
export function createSettings(
  ctx: S2Context,
  uploads: Uploads,
  requireSudo: () => void,
): SettingsModule {
  let state: State | null = null;
  let stateWorld: World | null = null;

  const current = (): State => {
    const world = ctx.world();

    if (state === null || stateWorld !== world) {
      state = initialState(world, ctx.now());
      stateWorld = world;
    }

    return state;
  };

  /** The settings page, with the viewer's DND exceptions. */
  const page = (): Settings => {
    const world = ctx.world();
    const now = ctx.now();
    const { settings } = current();

    const allowedPeople = [...world.dndAllowed]
      .flatMap((id) => {
        const user = world.users.get(id);

        return user === undefined ? [] : [{ userId: user.id, name: user.name }];
      })
      .sort((a, b) => a.name.localeCompare(b.name));

    const activeMutes = (mutes: Record<string, string | null>) =>
      Object.fromEntries(
        Object.entries(mutes).filter(([, until]) => until === null || Date.parse(until) > now),
      );

    return {
      ...settings,
      evaluatedAt: evaluationTime(now),
      notifications: {
        ...settings.notifications,
        allowedPeople,
        roomMuteUntil: activeMutes(settings.notifications.roomMuteUntil),
        roomCategoryMuteUntil: activeMutes(settings.notifications.roomCategoryMuteUntil),
        workspaceCategoryMuteUntil: activeMutes(settings.notifications.workspaceCategoryMuteUntil),
      },
    };
  };

  const update = (change: (settings: Settings) => Settings) => {
    const held = current();

    held.settings = { ...change(held.settings), revision: held.settings.revision + 1 };
    ctx.world().activityRevision++;
    const snapshot = page();
    ctx.publish([{ topic: "user", type: "settings.updated", data: snapshot }]);

    return ok(snapshot);
  };

  const renameViewer = (name: string, nickname: string | null, pronouns: string | null) => {
    const users = ctx.world().users;
    const viewer = users.get(VIEWER_ID);

    if (viewer !== undefined) {
      const user = {
        ...viewer,
        name: nickname ?? name,
        accountName: name,
        pronouns,
        updatedAt: rowTimestamp(ctx.now()),
      };

      users.set(VIEWER_ID, user);
      ctx.publish([{ topic: "user", type: "user.updated", data: user }]);
      ctx.publish(
        [...ctx.world().rooms.values()].flatMap((record) =>
          record.room.kind === "direct" && record.memberIds.includes(VIEWER_ID) && inSidebar(record)
            ? [
                {
                  topic: "user",
                  type: "sidebar.row.upserted",
                  data: { ...ctx.sidebarRow(record), refreshRoom: true },
                },
              ]
            : [],
        ),
      );
    }
  };

  const profile = (body: Json | undefined) => {
    const { settings } = current();
    const name = stringField(body, "name");
    const email = stringField(body, "emailAddress");
    const nickname = identityText(body, "nickname", 32, settings.profile.nickname);
    const pronouns = identityText(body, "pronouns", 40, settings.profile.pronouns);

    if (name !== null && name.trim() === "") throw validation("name", "can't be blank");

    const emailChanged = email !== null && email !== settings.profile.emailAddress;
    const newPassword = (stringField(body, "password") ?? "") !== "";

    if (emailChanged || newPassword) {
      const password = stringField(body, "currentPassword") ?? "";
      const { hasPassword } = settings.profile;

      if (hasPassword && password !== "" && password !== MOCK_PASSWORD) {
        throw validation("currentPassword", "is incorrect");
      }

      if (hasPassword && emailChanged && password === "") {
        throw validation("currentPassword", "is required to change your email address");
      }

      if (!hasPassword || password === "") requireSudo();
    }

    if (emailChanged && !email.includes("@")) throw validation("emailAddress", "is invalid");

    const bio = stringField(body, "bio");

    if (bio !== null && bio.length > 200) throw validation("bio", "is too long");

    renameViewer(name ?? settings.profile.name, nickname, pronouns);

    const github = stringField(body, "githubLogin");

    return update((held) => ({
      ...held,
      profile: {
        ...held.profile,
        name: name ?? held.profile.name,
        emailAddress: email ?? held.profile.emailAddress,
        bio: changedTo(bio, held.profile.bio),
        githubLogin: held.profile.githubVerified
          ? held.profile.githubLogin
          : changedTo(github, held.profile.githubLogin),
        pronouns,
        nickname,
        hasPassword: held.profile.hasPassword || newPassword,
      },
    }));
  };

  const avatar = (signedId: string | null) =>
    update((held) => ({
      ...held,
      profile: {
        ...held.profile,
        avatarUrl:
          signedId === null
            ? (ctx.world().users.get(VIEWER_ID)?.avatarUrl ?? held.profile.avatarUrl)
            : uploads.attachment(signedId).url,
        avatarAttached: signedId !== null,
      },
    }));

  /**
   * The profile banner, checked as the server checks the workspace banner. The viewer's user
   * carries it too, published with `user.updated` as the server does.
   */
  const banner = (body: Json | undefined) => {
    let image: ProfileImage | null = null;

    if (body !== undefined) {
      const signedId = stringField(body, "signedId");

      if (signedId === null) throw validation("signedId", "isn't an uploaded file");

      const checked = checkProfileImage(
        uploads.attachment(signedId),
        ctx.world().blobs.get(signedId)?.bytes ?? new Uint8Array(),
        "banner",
      );

      if ("error" in checked) throw validation("signedId", checked.error);

      image = checked;
    }

    const users = ctx.world().users;
    const viewer = users.get(VIEWER_ID);

    if (viewer !== undefined) {
      const user = {
        ...viewer,
        bannerUrl: image?.url ?? null,
        bannerStillUrl: image?.stillUrl ?? null,
        updatedAt: rowTimestamp(ctx.now()),
      };

      users.set(VIEWER_ID, user);
      ctx.publish([{ topic: "user", type: "user.updated", data: user }]);
    }

    return update((held) => ({
      ...held,
      profile: {
        ...held.profile,
        bannerUrl: image?.url ?? null,
        bannerStillUrl: image?.stillUrl ?? null,
      },
    }));
  };

  const appearance = (body: Json | undefined) =>
    update((held) => {
      const theme = stringField(body, "theme");
      const textSize = stringField(body, "textSize");
      const zone = stringField(body, "timeZone");
      const themes = ["system", "light", "dark"] as const;

      const sizes = [
        "smaller",
        "small",
        "default",
        "large",
        "larger",
        "extra_large",
        "largest",
      ] as const;

      return {
        ...held,
        appearance: {
          ...held.appearance,
          theme: themes.find((value) => value === theme) ?? held.appearance.theme,
          textSize: sizes.find((value) => value === textSize) ?? held.appearance.textSize,
          timeZone: changedTo(zone, held.appearance.timeZone),
          appearancePreferences: mergeAppearance(
            held.appearance.appearancePreferences,
            given(body, "appearancePreferences"),
          ),
        },
      };
    });

  const calls = (body: Json | undefined) => {
    const key = stringField(body, "pushToTalkKey");

    if (key !== null && key.length > 20) {
      throw validation("pushToTalkKey", "is too long (maximum is 20 characters)");
    }

    return update((held) => {
      const mode = stringField(body, "voiceMode");

      return {
        ...held,
        calls: {
          voiceMode:
            mode === "push_to_talk" || mode === "voice_activity" ? mode : held.calls.voiceMode,
          pushToTalkKey: key ?? held.calls.pushToTalkKey,
        },
      };
    });
  };

  const notificationLevel = (value: Json | undefined): NotificationLevel => {
    if (value === "everything" || value === "mentions" || value === "nothing") return value;
    throw validation("defaultNotificationLevel", "is invalid");
  };

  const volume = (body: Json | undefined, key: string) => {
    const value = intField(body, key);

    if (value === null || value < 0 || value > 100) {
      throw validation(key, "must be between 0 and 100");
    }

    return value;
  };

  const soundLibrary = (): NotificationSoundLibrary => {
    const { settings, library } = current();

    return { ...library, revision: settings.revision, evaluatedAt: evaluationTime(ctx.now()) };
  };

  const ownedSound = (id: number) => {
    const sound = current().library.sounds.find((each) => each.id === id);

    if (sound === undefined) throw notFound();

    return sound;
  };

  const selectSound = (sound: NotificationSound | null) => {
    const held = current();

    held.library = { ...held.library, selectedId: sound?.id ?? null };
    update((settings) => ({
      ...settings,
      notifications: {
        ...settings.notifications,
        messageSoundUrl: sound?.audioUrl ?? null,
        messageSoundVolume: sound?.volume ?? 100,
      },
    }));

    return ok(soundLibrary());
  };

  const addSound = (body: Json | undefined) => {
    const held = current();
    const library = held.library;
    const signedId = stringField(body, "signedId") ?? "";
    const audio = uploadedAudio(ctx, uploads, signedId, true);
    const audioUrl = attachmentOf(audio).url;

    const name = (stringField(body, "name") ?? "").trim();

    if (name === "" || [...name].length > 32) {
      throw validation("name", "must be between 1 and 32 characters");
    }

    if (library.sounds.length >= library.capacity) {
      throw validation("base", "notification sound limit reached (limit: 20 sounds)");
    }

    const sound: NotificationSound = {
      id: held.nextSoundId++,
      name,
      volume: 100,
      audioUrl,
      createdAt: timestamp(ctx.now()),
    };

    ctx.world().notificationSoundUploads.add(signedId);
    ctx.world().blobs.set(signedId, audio);
    held.library = { ...library, sounds: [...library.sounds, sound] };

    return ok(soundLibrary(), 201);
  };

  const editSound = (id: number, body: Json | undefined) => {
    const held = current();
    const sound = { ...ownedSound(id), volume: volume(body, "volume") };

    held.library = {
      ...held.library,
      sounds: held.library.sounds.map((each) => (each.id === id ? sound : each)),
    };

    return held.library.selectedId === id ? selectSound(sound) : ok(soundLibrary());
  };

  const deleteSound = (id: number) => {
    const held = current();
    const sound = ownedSound(id);

    held.library = {
      ...held.library,
      sounds: held.library.sounds.filter((each) => each !== sound),
    };

    return held.library.selectedId === id ? selectSound(null) : ok(soundLibrary());
  };

  const notifications = (body: Json | undefined) => {
    const keywords = stringArrayField(body, "keywordAlerts");

    if (keywords !== null && keywords.length > 20) {
      throw validation("keywordAlerts", "can't have more than 20 keywords");
    }

    const inbox = given(body, "inbox");

    return update((held) => {
      const flag = (key: string, fallback: boolean) => booleanField(body, key) ?? fallback;
      const n = held.notifications;
      const defaultLevel = given(body, "defaultNotificationLevel");
      const roomNotification = given(body, "roomNotification");
      const roomMute = given(body, "roomMute");
      const roomCategoryMute = given(body, "roomCategoryMute");
      const workspaceCategoryMute = given(body, "workspaceCategoryMute");
      const roomNotificationLevels = { ...n.roomNotificationLevels };
      const roomMuteUntil = { ...n.roomMuteUntil };
      const roomCategoryMuteUntil = { ...n.roomCategoryMuteUntil };
      const workspaceCategoryMuteUntil = { ...n.workspaceCategoryMuteUntil };

      const applyMute = (
        target: Record<string, string | null>,
        id: number,
        duration: string | null,
        fieldName: string,
      ) => {
        if (duration === "off") delete target[String(id)];
        else if (duration === "forever") target[String(id)] = null;
        else {
          const seconds = new Map<string, number>([
            ["minutes15", 900],
            ["hour1", 3600],
            ["hours8", 28800],
            ["hours24", 86400],
          ]).get(duration ?? "");

          if (seconds === undefined) throw validation(fieldName, "is invalid");
          target[String(id)] = new Date(ctx.now() + seconds * 1000).toISOString();
        }
      };

      if (isRecord(roomNotification)) {
        const roomId = intField(roomNotification, "roomId");

        if (roomId === null || !ctx.world().rooms.has(roomId)) throw notFound("Room");
        roomNotificationLevels[String(roomId)] =
          roomNotification.level === null ? null : notificationLevel(roomNotification.level);
      }

      if (isRecord(roomMute)) {
        const roomId = intField(roomMute, "roomId");

        if (roomId === null || !ctx.world().rooms.has(roomId)) throw notFound("Room");
        applyMute(roomMuteUntil, roomId, stringField(roomMute, "duration"), "roomMute");
      }

      if (isRecord(roomCategoryMute)) {
        const categoryId = intField(roomCategoryMute, "categoryId");

        if (
          categoryId === null ||
          !ctx.world().categories.some((category) => category.id === categoryId)
        ) {
          throw notFound("Category");
        }

        applyMute(
          roomCategoryMuteUntil,
          categoryId,
          stringField(roomCategoryMute, "duration"),
          "roomCategoryMute",
        );
      }

      if (isRecord(workspaceCategoryMute)) {
        const categoryId = intField(workspaceCategoryMute, "categoryId");

        if (
          categoryId === null ||
          !ctx.world().workspaceCategories.some((category) => category.id === categoryId)
        ) {
          throw notFound("Shared category");
        }

        applyMute(
          workspaceCategoryMuteUntil,
          categoryId,
          stringField(workspaceCategoryMute, "duration"),
          "workspaceCategoryMute",
        );
      }

      return {
        ...held,
        notifications: {
          ...n,
          defaultNotificationLevel:
            defaultLevel === undefined || defaultLevel === null
              ? n.defaultNotificationLevel
              : notificationLevel(defaultLevel),
          roomNotificationLevels,
          roomMuteUntil,
          roomCategoryMuteUntil,
          workspaceCategoryMuteUntil,
          dndEnabled: flag("dndEnabled", n.dndEnabled),
          quietHoursEnabled: flag("quietHoursEnabled", n.quietHoursEnabled),
          quietHoursStart: stringField(body, "quietHoursStart") ?? n.quietHoursStart,
          quietHoursEnd: stringField(body, "quietHoursEnd") ?? n.quietHoursEnd,
          meetingDndEnabled: flag("meetingDndEnabled", n.meetingDndEnabled),
          oooNotifyEnabled: flag("oooNotifyEnabled", n.oooNotifyEnabled),
          keywordAlerts: keywords ?? n.keywordAlerts,
          inbox: n.inbox.map((entry) => {
            const value = isRecord(inbox) ? inbox[entry.key] : undefined;

            return isBoolean(value) ? { ...entry, enabled: value } : entry;
          }),
          messageSound: flag("messageSound", n.messageSound),
          messageChimeVolume:
            given(body, "messageChimeVolume") === undefined
              ? n.messageChimeVolume
              : volume(body, "messageChimeVolume"),
        },
      };
    });
  };

  /** The classic out-of-office presets, from the mock's clock. */
  const oooEnd = (preset: string, custom: string | null): number => {
    const now = ctx.now();

    if (preset === "tomorrow") return now + DAY_MS;

    if (preset === "monday") return now + ((8 - new Date(now).getUTCDay()) % 7 || 7) * DAY_MS;

    if (preset === "week") return now + 7 * DAY_MS;

    const at = custom === null ? Number.NaN : Date.parse(`${custom}Z`);

    if (!Number.isFinite(at) || at <= now) {
      throw validation("oooUntil", "needs a future date and time");
    }

    return at;
  };

  const status = (body: Json | undefined) => {
    const preset = stringField(body, "oooPreset");
    const until = preset === null ? null : oooEnd(preset, stringField(body, "oooUntilCustom"));

    return update((held) => {
      let next = { ...held.status };
      const presence = stringField(body, "presenceSetting");

      if (presence === "auto" || presence === "dnd" || presence === "invisible") {
        next.presenceSetting = presence;
      }

      if (booleanField(body, "clearCustomStatus") === true) {
        next = {
          ...next,
          customStatusEmoji: null,
          customStatusText: null,
          customStatusExpiresAt: null,
        };
      } else if (
        given(body, "customStatusText") !== undefined ||
        given(body, "customStatusEmoji") !== undefined
      ) {
        const text = stringField(body, "customStatusText") ?? "";
        const emoji = stringField(body, "customStatusEmoji") ?? "";
        const expiry = stringField(body, "customStatusExpiresIn");
        const ms = [...EXPIRY_MS].find(([key]) => key === expiry)?.[1] ?? null;

        next = {
          ...next,
          customStatusText: text === "" ? null : text,
          customStatusEmoji: emoji === "" ? null : emoji,
          customStatusExpiresAt:
            ms === null || (text === "" && emoji === "") ? null : timestamp(ctx.now() + ms),
        };
      }

      const meeting = booleanField(body, "meetingStatusEnabled");
      const calendar = booleanField(body, "oooCalendarEnabled");

      if (meeting !== null) next.meetingStatusEnabled = meeting;

      if (calendar !== null) next.oooCalendarEnabled = calendar;

      if (booleanField(body, "clearOoo") === true) {
        next = { ...next, oooUntil: null, oooManual: false, oooNote: null };
      } else {
        if (until !== null) next = { ...next, oooUntil: timestamp(until), oooManual: true };

        const note = stringField(body, "oooNote");

        if (note !== null) next.oooNote = note === "" ? null : note;
      }

      return { ...held, status: next };
    });
  };

  const allowance = (userId: number, allowed: boolean) => {
    const world = ctx.world();
    const user = world.users.get(userId);

    if (user === undefined || user.status !== "active" || user.role === "bot") {
      throw notFound("User not found");
    }

    if (userId === VIEWER_ID) throw validation("userId", "can't be you");

    if (allowed) world.dndAllowed.add(userId);
    else world.dndAllowed.delete(userId);

    return update((held) => held);
  };

  const sessionList = (notice: string | null): SessionList => ({
    sessions: current().sessions,
    notice,
  });

  const revoke = (id: number) => {
    const held = current();
    const session = held.sessions.find((candidate) => candidate.id === id);

    if (session === undefined) throw notFound();

    if (session.current) throw plainError(401, "Unauthorized", "Signed out");

    held.sessions = held.sessions.filter((candidate) => candidate.id !== id);

    return ok(sessionList("Signed out that session."));
  };

  const revokeOthers = () => {
    const held = current();
    const count = held.sessions.filter((session) => !session.current).length;

    held.sessions = held.sessions.filter((session) => session.current);

    return ok(sessionList(signedOutNotice(count)));
  };

  const removePush = (id: number) => {
    const held = current();

    held.pushKeys.delete(id);

    held.push = {
      pushSubscriptions: held.push.pushSubscriptions.filter(
        (subscription) => subscription.id !== id,
      ),
    };

    return ok(held.push);
  };

  const createPush = (body: Json | undefined) => {
    const endpoint = stringField(body, "endpoint");
    const p256dhKey = stringField(body, "p256dhKey");
    const authKey = stringField(body, "authKey");

    if (endpoint === null || p256dhKey === null || authKey === null) {
      throw validation("endpoint", "The push endpoint and keys must be strings.");
    }

    let url: URL;

    try {
      url = new URL(endpoint);
    } catch {
      throw validation("endpoint", "The push endpoint is not valid.");
    }

    const permitted = [
      "jmt17.google.com",
      "fcm.googleapis.com",
      "updates.push.services.mozilla.com",
      "web.push.apple.com",
      "notify.windows.com",
    ];

    if (
      url.protocol !== "https:" ||
      url.port !== "" ||
      !permitted.some((host) => url.hostname === host || url.hostname.endsWith(`.${host}`))
    ) {
      throw validation("endpoint", "The push endpoint is not a permitted push service.");
    }

    const held = current();

    const existing = [...held.pushKeys].find(
      ([, keys]) =>
        keys.endpoint === endpoint && keys.p256dhKey === p256dhKey && keys.authKey === authKey,
    );

    if (existing !== undefined) return ok(held.push);

    const id =
      Math.max(0, ...held.push.pushSubscriptions.map((subscription) => subscription.id)) + 1;

    held.pushKeys.set(id, { endpoint, p256dhKey, authKey });
    held.push = {
      pushSubscriptions: [
        ...held.push.pushSubscriptions,
        { id, endpoint, browser: "Chrome", version: "144", platform: "Linux" },
      ],
    };

    return ok(held.push);
  };

  /**
   * A connect or disconnect, as the classic profile's: the password confirmation first, then the
   * change and its notice. `change` may refuse with the classic alert.
   */
  const integration = (
    change: (held: Settings) => { readonly settings: Settings; readonly notice: string },
  ) => {
    requireSudo();

    const held = current();
    const next = change(held.settings);
    const integrations: IntegrationSettings = next.settings.integrations;

    held.settings = next.settings;

    return ok({ integrations, notice: next.notice });
  };

  /**
   * A pasted token as the services answer it in the mock: blank is refused, `bad…` is rejected,
   * `offline…` can't be reached and (Fizzy) `none…` has no account; anything else connects.
   */
  const checkToken = (service: "GitHub" | "Fizzy", body: Json | undefined): void => {
    const token = (stringField(body, "accessToken") ?? "").trim();

    if (token === "") throw refused(`Paste a token to connect ${service}.`);

    if (token.startsWith("bad"))
      throw refused(`${service} rejected that token. Check it and try again.`);

    if (token.startsWith("offline")) throw refused(`Could not reach ${service}. Try again.`);

    if (service === "Fizzy" && token.startsWith("none")) {
      throw refused("That token has no Fizzy account to use.");
    }
  };

  const connectGithub = (body: Json | undefined) =>
    integration((held) => {
      checkToken("GitHub", body);

      return {
        settings: {
          ...held,
          profile: { ...held.profile, githubLogin: "riel", githubVerified: true },
          integrations: {
            ...held.integrations,
            github: { state: "connected", name: "riel", workspace: null, appToken: false },
          },
        },
        notice: "GitHub connected as riel.",
      };
    });

  const connectFizzy = (body: Json | undefined) =>
    integration((held) => {
      checkToken("Fizzy", body);

      return {
        settings: {
          ...held,
          integrations: {
            ...held.integrations,
            fizzy: { state: "connected", name: "Riel", workspace: "Smart Data", appToken: false },
          },
        },
        notice: "Fizzy connected as Riel (Smart Data).",
      };
    });

  const disconnect = (service: "github" | "fizzy") =>
    integration((held) => ({
      settings: {
        ...held,
        profile: service === "github" ? { ...held.profile, githubVerified: false } : held.profile,
        integrations: { ...held.integrations, [service]: { state: "missing" } },
      },
      notice: service === "github" ? "GitHub disconnected." : "Fizzy disconnected.",
    }));

  // Dropping Google deletes the meeting cache, so a calendar out of office ends; a manual one
  // stays (`ooo_until_effective`).
  const disconnectGoogle = () =>
    integration((held) => ({
      settings: {
        ...held,
        status: held.status.oooManual ? held.status : { ...held.status, oooUntil: null },
        integrations: {
          ...held.integrations,
          google: {
            ...held.integrations.google,
            connected: false,
            calendar: false,
            drive: false,
            email: null,
          },
        },
      },
      notice: "Google Calendar disconnected.",
    }));

  const muteActive = (mutes: Record<string, string | null>, id: number): boolean => {
    const key = String(id);

    if (!Object.hasOwn(mutes, key)) return false;

    const until = mutes[key];

    return until === null || (until !== undefined && Date.parse(until) > ctx.now());
  };

  const isRoomMuted = (record: RoomRecord): boolean => {
    const { notifications } = current().settings;

    if (muteActive(notifications.roomMuteUntil, record.room.id)) return true;

    if (record.membership.favoritePosition !== null) return false;

    if (record.membership.roomCategoryId !== null) {
      return muteActive(notifications.roomCategoryMuteUntil, record.membership.roomCategoryId);
    }

    if (record.room.kind !== "direct") {
      const workspaceCategoryId =
        ctx.world().workspacePlacements.get(record.room.id)?.categoryId ?? null;

      if (workspaceCategoryId !== null) {
        return muteActive(notifications.workspaceCategoryMuteUntil, workspaceCategoryId);
      }
    }

    return false;
  };

  return {
    explicitRoomNotification: (roomId, changed) => {
      const held = current();
      const roomNotificationLevels = { ...held.settings.notifications.roomNotificationLevels };
      const overridden = String(roomId) in roomNotificationLevels;

      delete roomNotificationLevels[String(roomId)];
      held.settings = {
        ...held.settings,
        revision: held.settings.revision + (changed || overridden ? 1 : 0),
        notifications: { ...held.settings.notifications, roomNotificationLevels },
      };

      if (changed || overridden) ctx.world().activityRevision++;

      return page();
    },
    isRoomMuted,
    revision: () => current().settings.revision,
    primaryAddress: {
      get: () => current().settings.profile.emailAddress,
      set: (emailAddress) => {
        update((held) => ({ ...held, profile: { ...held.profile, emailAddress } }));
      },
    },
    dropPassword: () => {
      update((held) => ({ ...held, profile: { ...held.profile, hasPassword: false } }));
    },
    appearance: () => {
      const { theme, textSize, appearancePreferences } = current().settings.appearance;

      return {
        theme,
        textSize,
        appearancePreferences: parseJson(JSON.stringify(appearancePreferences)) ?? null,
      };
    },
    routes: [
      route("GET", /^\/settings$/, () => ok(page())),
      route("PATCH", /^\/settings\/profile$/, ({ body }) => profile(body)),
      route("PUT", /^\/settings\/avatar$/, ({ body }) => {
        const signedId = stringField(body, "signedId");

        if (signedId === null) throw validation("signedId", "is invalid");

        return avatar(signedId);
      }),
      route("DELETE", /^\/settings\/avatar$/, () => avatar(null)),
      route("PUT", /^\/settings\/banner$/, ({ body }) => banner(body ?? {})),
      route("DELETE", /^\/settings\/banner$/, () => banner(undefined)),
      route("PATCH", /^\/settings\/appearance$/, ({ body }) => appearance(body)),
      route("PATCH", /^\/settings\/calls$/, ({ body }) => calls(body)),
      route("PATCH", /^\/settings\/summary$/, ({ body }) => {
        const held = current();
        const rawAgent = field(body, "summaryAgentId");
        let summaryAgentId: number | null;

        if (rawAgent === null || rawAgent === undefined) {
          summaryAgentId = null;
        } else {
          const parsed = intField(body, "summaryAgentId");

          if (parsed === null || parsed <= 0) {
            throw validation("summaryAgentId", "must be a valid agent id or null");
          }

          summaryAgentId = parsed;
        }

        const rawPrompt = (stringField(body, "summaryPrompt") ?? "").trim();

        if (rawPrompt.includes("\0") || rawPrompt.length > 2000) {
          throw validation("summaryPrompt", "is too long (maximum is 2000 characters)");
        }

        held.settings = {
          ...held.settings,
          summary: {
            summaryAgentId,
            summaryPrompt: rawPrompt,
            maxPromptChars: 2000,
          },
        };

        return ok(page());
      }),
      route("GET", /^\/settings\/notification_sounds$/, () => ok(soundLibrary())),
      route("POST", /^\/settings\/notification_sounds$/, ({ body }) => addSound(body)),
      route("PATCH", /^\/settings\/notification_sounds\/(\d+)$/, (request) =>
        editSound(firstId(request), request.body),
      ),
      route("DELETE", /^\/settings\/notification_sounds\/(\d+)$/, (request) =>
        deleteSound(firstId(request)),
      ),
      route("PUT", /^\/settings\/notification_sound$/, ({ body }) => {
        if (field(body, "soundId") === null) return selectSound(null);

        const id = intField(body, "soundId");

        if (id === null) throw validation("soundId", "is invalid");

        return selectSound(ownedSound(id));
      }),
      route("PATCH", /^\/settings\/notifications$/, ({ body }) => notifications(body)),
      route("PATCH", /^\/settings\/status$/, ({ body }) => status(body)),
      route("POST", /^\/settings\/dnd_allowances\/(\d+)$/, (request) =>
        allowance(firstId(request), true),
      ),
      route("DELETE", /^\/settings\/dnd_allowances\/(\d+)$/, (request) =>
        allowance(firstId(request), false),
      ),
      route("GET", /^\/settings\/sessions$/, () => ok(sessionList(null))),
      route("POST", /^\/settings\/sessions\/revoke_others$/, () => revokeOthers()),
      route("DELETE", /^\/settings\/sessions\/(\d+)$/, (request) => revoke(firstId(request))),
      route("PUT", /^\/settings\/github_connection$/, ({ body }) => connectGithub(body)),
      route("DELETE", /^\/settings\/github_connection$/, () => disconnect("github")),
      route("PUT", /^\/settings\/fizzy_connection$/, ({ body }) => connectFizzy(body)),
      route("DELETE", /^\/settings\/fizzy_connection$/, () => disconnect("fizzy")),
      route("POST", /^\/google\/connect$/, () => {
        requireSudo();

        return ok({
          kind: "navigate",
          location: "https://accounts.google.com/o/oauth2/v2/auth?client_id=mock",
        });
      }),
      route("DELETE", /^\/settings\/google_connection$/, () => disconnectGoogle()),
      route("GET", /^\/settings\/push_subscriptions$/, () => ok(current().push)),
      route("GET", /^\/settings\/push_subscriptions\/key$/, () =>
        ok({ publicKey: MOCK_PUSH_PUBLIC_KEY } satisfies PushPublicKey),
      ),
      route("POST", /^\/settings\/push_subscriptions$/, ({ body }) => createPush(body)),
      route("POST", /^\/settings\/push_subscriptions\/(\d+)\/test$/, (request) => {
        const id = firstId(request);

        if (!current().push.pushSubscriptions.some((subscription) => subscription.id === id)) {
          throw notFound();
        }

        return noContent();
      }),
      route("DELETE", /^\/settings\/push_subscriptions\/(\d+)$/, (request) =>
        removePush(firstId(request)),
      ),
    ],
  };
}
