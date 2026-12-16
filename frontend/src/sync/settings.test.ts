import { afterAll, afterEach, expect, it, vi } from "vitest";
import { SEED_IDS } from "../../mock/server.ts";
import { me, sidebar } from "../api/endpoints.ts";
import { Validation } from "../api/errors.ts";
import { settings as loadSettings, updateAppearance } from "../api/settings-endpoints.ts";
import { meFixture } from "../api/testing.ts";
import type { AppearancePreferences } from "../gen/AppearancePreferences.ts";
import {
  appearanceSnapshot,
  applyAccountAppearance,
  restoreAppearance,
  setPalette,
  setPersonalAppearanceOverride,
} from "../lib/appearance.ts";
import { PALETTE_FIELDS, setFieldColour, tokensPayload } from "../lib/custom-palette.ts";
import { roomCategoryMuted, roomMuted } from "../store/notification-preferences.ts";
import { organizedSidebar } from "../store/organize.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import { installMockNetwork } from "../test/mock-network.ts";
import * as activity from "./activity-actions.ts";
import { setInvolvement } from "./organize-actions.ts";
import { runAction } from "./runtime.ts";
import { applySettingsSnapshot, beginSettingsEpoch } from "./settings-snapshot.ts";
import {
  followAccountAppearance,
  followNotificationPreferences,
  saveAccountPersonalAppearance,
  settings,
} from "./settings.ts";
import { emitResync } from "./signals.ts";

const network = installMockNetwork();

const DANGER = PALETTE_FIELDS.find((field) => field.token === "--danger-text") ?? {
  token: "--danger-text",
  label: "Danger",
  hint: "",
};

const fetch = globalThis.fetch;

let intercept: typeof fetch = fetch;

vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => intercept(input, init));

afterAll(() => {
  vi.restoreAllMocks();
  network.restore();
});

afterEach(() => {
  intercept = fetch;
  beginSettingsEpoch();
  mutations.reset();
});

async function personalAccount(
  preferences: Extract<
    NonNullable<Parameters<typeof settings.updateAppearance>[0]["appearancePreferences"]>,
    Readonly<Record<string, AppearancePreferences>>
  >,
) {
  localStorage.clear();
  restoreAppearance();
  await settings.updateAppearance({
    appearancePreferences: {
      palette: null,
      font: null,
      density: null,
      motion: null,
      tokens: null,
      lightTokens: null,
      darkTokens: null,
      ...preferences,
    },
  });
  const account = await runAction(me());
  mutations.setMe(account);
  applyAccountAppearance(account.preferences);
}

it("saves personal choices while keeping semantic tokens and a device override", async () => {
  await personalAccount({ version: 1, palette: "rose", tokens: { "--accent": "#123abc" } });
  setPalette("ember");
  await saveAccountPersonalAppearance({ palette: "ocean", font: "mono" });
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "ocean",
    font: "mono",
    tokens: { "--accent": "#123abc" },
  });
  expect(appearanceSnapshot()).toMatchObject({ palette: "ember", font: "mono" });
  setPersonalAppearanceOverride(false);
  expect(appearanceSnapshot().palette).toBe("ocean");
  expect(document.documentElement.style.getPropertyValue("--accent")).toBe("#123abc");
});

it("serializes rapid personal saves without losing earlier choices", async () => {
  await personalAccount({ version: 1 });
  await Promise.all([
    saveAccountPersonalAppearance({ palette: "forest" }),
    saveAccountPersonalAppearance({ font: "serif", density: "compact", motion: "reduce" }),
  ]);
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "forest",
    font: "serif",
    density: "compact",
    motion: "reduce",
  });
});

it("sends only changed personal fields, including explicit clears", async () => {
  await personalAccount({ version: 1, palette: "ocean", font: "serif" });
  const bodies: unknown[] = [];
  intercept = async (input, init) => {
    if (String(input).endsWith("/settings/appearance") && init?.body !== undefined) {
      bodies.push(await new Response(init.body).json());
    }

    return fetch(input, init);
  };

  await saveAccountPersonalAppearance({ font: "mono" });
  await saveAccountPersonalAppearance({ palette: null });
  expect(bodies).toEqual([
    { theme: null, textSize: null, timeZone: null, appearancePreferences: { font: "mono" } },
    { theme: null, textSize: null, timeZone: null, appearancePreferences: { palette: null } },
  ]);
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    font: "mono",
  });
});

it("saves custom palette colours as one tokens field and clears them with null", async () => {
  await personalAccount({ version: 1, palette: "ocean", tokens: { "--accent": "#123abc" } });
  const bodies: unknown[] = [];
  intercept = async (input, init) => {
    if (String(input).endsWith("/settings/appearance") && init?.body !== undefined) {
      bodies.push(await new Response(init.body).json());
    }

    return fetch(input, init);
  };

  const edited = setFieldColour({ "--accent": "#123abc" }, DANGER, "#cc0000");

  await saveAccountPersonalAppearance({ tokens: tokensPayload(edited) });
  expect(document.documentElement.style.getPropertyValue("--danger-text")).toBe("#cc0000");
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "ocean",
    tokens: { "--accent": "#123abc", "--danger": "#cc0000", "--danger-text": "#cc0000" },
  });

  await saveAccountPersonalAppearance({ tokens: tokensPayload({}) });
  expect(bodies).toEqual([
    {
      theme: null,
      textSize: null,
      timeZone: null,
      appearancePreferences: {
        tokens: { "--accent": "#123abc", "--danger": "#cc0000", "--danger-text": "#cc0000" },
      },
    },
    { theme: null, textSize: null, timeZone: null, appearancePreferences: { tokens: null } },
  ]);
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "ocean",
  });
  expect(document.documentElement.style.getPropertyValue("--danger-text")).toBe("");
});

it("saves lightTokens and darkTokens independently and migrates legacy flat tokens atomically", async () => {
  await personalAccount({
    version: 1,
    palette: "ocean",
    tokens: { "--bg-pane": "#ffffff", "--text": "#0d0d12" },
  });

  // Saving darkTokens alone migrates legacy light tokens into lightTokens without losing them.
  await saveAccountPersonalAppearance({ darkTokens: { "--bg-pane": "#10141c" } });
  expect(document.documentElement.style.getPropertyValue("--bg-pane")).toBe("#ffffff");
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "ocean",
    lightTokens: { "--bg-pane": "#ffffff", "--text": "#0d0d12" },
    darkTokens: { "--bg-pane": "#10141c" },
  });

  await saveAccountPersonalAppearance({ darkTokens: null });
  expect((await settings.load()).appearance.appearancePreferences).toEqual({
    version: 1,
    palette: "ocean",
    lightTokens: { "--bg-pane": "#ffffff", "--text": "#0d0d12" },
  });
});

it("keeps Forest when an Ocean save's held me response arrives after a settings.updated event", async () => {
  await personalAccount({ version: 1 });
  const started = held<void>();
  const gate = held<void>();
  const released = held<void>();
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/me")) {
      started.release();
      await gate.promise;
      released.release();
    }

    return response;
  };

  const stop = followAccountAppearance();

  try {
    await saveAccountPersonalAppearance({ palette: "ocean" });
    await started.promise;

    const event = {
      type: "settings.updated",
      data: await runAction(
        updateAppearance({
          theme: null,
          textSize: null,
          timeZone: null,
          appearancePreferences: { palette: "forest" },
        }),
      ),
    };

    applySettingsSnapshot(event.data);
    expect(appearanceSnapshot().palette).toBe("forest");
    gate.release();
    await released.promise;
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(appearanceSnapshot().palette).toBe("forest");
    expect(store.getState().me?.preferences.appearancePreferences).toEqual({
      version: 1,
      palette: "forest",
    });
  } finally {
    gate.release();
    stop();
  }
});

it.each(["load", "save"])(
  "drops a held settings %s response from the previous server epoch",
  async (kind) => {
    await personalAccount({ version: 1, palette: "forest" });
    const before = await settings.load();
    const started = held<void>();
    const gate = held<void>();
    intercept = async (input, init) => {
      const response = await fetch(input, init);

      if (String(input).endsWith(kind === "load" ? "/settings" : "/settings/appearance")) {
        started.release();
        await gate.promise;

        return new Response(JSON.stringify({ ...before, revision: 100 }));
      }

      return response;
    };

    const old =
      kind === "load" ? settings.load() : saveAccountPersonalAppearance({ palette: "ember" });

    const rejected = expect(old).rejects.toThrow("The server restarted");

    try {
      await started.promise;
      beginSettingsEpoch();
      applySettingsSnapshot({
        ...before,
        revision: 1,
        appearance: {
          ...before.appearance,
          theme: "light",
          appearancePreferences: { version: 1, palette: "ocean" },
        },
      });
      gate.release();
      await rejected;
      expect(appearanceSnapshot()).toMatchObject({ accountTheme: "light", palette: "ocean" });
      expect(store.getState().me?.preferences).toMatchObject({
        settingsRevision: 1,
        theme: "light",
        appearancePreferences: { version: 1, palette: "ocean" },
      });
    } finally {
      gate.release();
      intercept = fetch;
    }
  },
);

it("drops a held me refresh from the previous server epoch", async () => {
  await personalAccount({ version: 1 });
  const before = await settings.load();
  const started = held<void>();
  const gate = held<void>();
  const released = held<void>();
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/me")) {
      started.release();
      await gate.promise;
      released.release();

      return new Response(
        JSON.stringify({
          ...meFixture,
          user: {
            ...meFixture.user,
            id: before.profile.userId,
            name: "Old epoch",
            updatedAt: "2026-10-10T12:00:00.000000Z",
          },
          preferences: {
            ...meFixture.preferences,
            settingsRevision: 100,
            theme: "dark",
            appearancePreferences: { version: 1, palette: "forest" },
          },
        }),
      );
    }

    return response;
  };

  try {
    await settings.updateAppearance({ theme: "dark" });
    await started.promise;
    const viewer = store.getState().me?.user;
    beginSettingsEpoch();
    applySettingsSnapshot({
      ...before,
      revision: 1,
      appearance: {
        ...before.appearance,
        theme: "light",
        appearancePreferences: { version: 1, palette: "ocean" },
      },
    });
    gate.release();
    await released.promise;
    await vi.waitFor(() =>
      expect(store.getState().me?.preferences).toMatchObject({
        settingsRevision: 1,
        theme: "light",
      }),
    );
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(store.getState().me?.user).toEqual(viewer);
    expect(store.getState().me?.preferences).toMatchObject({
      settingsRevision: 1,
      theme: "light",
      appearancePreferences: { version: 1, palette: "ocean" },
    });
  } finally {
    gate.release();
  }
});

it("restores the previous account appearance after a rejected save", async () => {
  await personalAccount({ version: 1, palette: "ocean" });
  intercept = async (input, init) =>
    String(input).endsWith("/settings/appearance")
      ? new Response(
          JSON.stringify({
            error: new Validation({
              message: "Appearance rejected",
              fields: { appearancePreferences: ["not allowed"] },
            }),
          }),
          { status: 422, headers: { "content-type": "application/json" } },
        )
      : fetch(input, init);
  await expect(saveAccountPersonalAppearance({ palette: "rose" })).rejects.toMatchObject({
    message: "Appearance rejected",
  });
  expect(appearanceSnapshot().palette).toBe("ocean");
});

it("ignores an older settings.updated event after applying a newer me response", async () => {
  await personalAccount({ version: 1, palette: "ocean" });
  const older = await settings.load();
  const stop = followAccountAppearance();

  try {
    await runAction(
      updateAppearance({
        theme: null,
        textSize: null,
        timeZone: null,
        appearancePreferences: { palette: "forest" },
      }),
    );
    mutations.setMe(await runAction(me()));
    expect(appearanceSnapshot().palette).toBe("forest");
    applySettingsSnapshot(older);
    expect(appearanceSnapshot().palette).toBe("forest");
    expect(store.getState().me?.preferences.appearancePreferences).toEqual({
      version: 1,
      palette: "forest",
    });
  } finally {
    stop();
  }
});

it("leaves a newer appearance version intact rather than replacing it with v1", async () => {
  const future = { version: 99, future: { retain: [1, 2, 3] } };
  await personalAccount(future);
  await expect(saveAccountPersonalAppearance({ palette: "rose" })).rejects.toThrow(
    "newer Smartfire client",
  );
  expect((await settings.load()).appearance.appearancePreferences).toEqual(future);
});

function held<A>() {
  let release: (value: A) => void = () => undefined;

  const promise = new Promise<A>((resolve) => {
    release = resolve;
  });

  return { promise, release };
}

it("refreshes a missed room mute on user-topic resync and rejects an older held read", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  mutations.setMe(await runAction(me()));
  const started = held<void>();
  const gate = held<void>();
  let delay = true;
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/settings") && delay) {
      delay = false;
      started.release();
      await gate.promise;
    }

    return response;
  };

  const stop = followNotificationPreferences();

  try {
    await started.promise;

    const changed = await fetch("/api/v1/settings/notifications", {
      method: "PATCH",
      headers: {
        "content-type": "application/json",
        "x-csrf-token": network.server.csrfToken(),
      },
      body: JSON.stringify({ roomMute: { roomId, duration: "forever" } }),
    });

    expect(changed.status).toBe(200);
    emitResync(["user"]);
    await vi.waitFor(() =>
      expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
        true,
      ),
    );
    gate.release();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
      true,
    );
  } finally {
    gate.release();
    stop();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  }
});

it("keeps an explicit room choice when a held settings GET arrives without another fetch", async () => {
  const roomId = SEED_IDS.rooms.general;
  const since = sidebarRowClock();

  mutations.loadSidebar(await runAction(sidebar()), since);
  await settings.updateNotifications({
    defaultNotificationLevel: "nothing",
    roomNotification: { roomId, level: null },
  });
  expect(organizedSidebar(store.getState().sidebar).rows[roomId]?.membership.involvement).toBe(
    "nothing",
  );
  const started = held<void>();
  const gate = held<void>();
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/settings")) {
      started.release();
      await gate.promise;
    }

    return response;
  };

  const older = settings.load();
  await started.promise;
  await runAction(setInvolvement(roomId, "everything"));
  expect(organizedSidebar(store.getState().sidebar).rows[roomId]?.membership.involvement).toBe(
    "everything",
  );
  gate.release();
  const answered = await older;
  expect(answered.notifications.defaultNotificationLevel).toBe("nothing");
  expect(answered.notifications.roomNotificationLevels[String(roomId)]).toBeUndefined();
  expect(
    store.getState().sidebar.notificationPreferences?.roomNotificationLevels[String(roomId)],
  ).toBeUndefined();
  expect(organizedSidebar(store.getState().sidebar).rows[roomId]?.membership.involvement).toBe(
    "everything",
  );
});

it("keeps expired mutes out of settings when an earlier equal-revision GET arrives last", async () => {
  const roomId = SEED_IDS.rooms.general;
  const saved = await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });
  const started = held<void>();
  const gate = held<void>();
  let delay = true;
  intercept = async (input, init) => {
    if (String(input).endsWith("/settings")) {
      const older = delay;
      delay = false;

      const response = Response.json({
        ...saved,
        evaluatedAt: older ? "2035-01-01T12:14:59.999999999Z" : "2035-01-01T12:15:00.000000000Z",
        notifications: {
          ...saved.notifications,
          roomMuteUntil: older ? saved.notifications.roomMuteUntil : {},
        },
      });

      if (older) {
        started.release();
        await gate.promise;
      }

      return response;
    }

    return fetch(input, init);
  };

  const older = settings.load();
  await started.promise;
  await settings.load();
  gate.release();
  expect((await older).notifications.roomMuteUntil).toEqual({});
  expect(store.getState().sidebar.notificationPreferences?.roomMuteUntil).toEqual({});
});

it("applies a mute committed after a GET even when its PATCH started first", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  const started = held<void>();
  const gate = held<void>();
  intercept = async (input, init) => {
    if (String(input).endsWith("/settings/notifications")) {
      started.release();
      await gate.promise;
    }

    return fetch(input, init);
  };

  const pending = settings.updateNotifications({ roomMute: { roomId, duration: "forever" } });
  await started.promise;
  const before = await settings.load();
  expect(roomMuted(before.notifications, roomId, Date.now())).toBe(false);
  gate.release();
  const saved = await pending;
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );
  expect(roomMuted(saved.notifications, roomId, Date.now())).toBe(true);
  expect(roomMuted((await settings.load()).notifications, roomId, Date.now())).toBe(true);
});

it.each(["PATCH", "GET"])(
  "keeps a room mute when an older settings PATCH lands after a newer %s",
  async (newerMethod) => {
    const roomId = SEED_IDS.rooms.general;
    await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
    const started = held<void>();
    const gate = held<void>();
    let delay = true;
    intercept = async (input, init) => {
      const response = await fetch(input, init);

      if (String(input).endsWith("/settings/notifications") && delay) {
        delay = false;
        started.release();
        await gate.promise;
      }

      return response;
    };

    const older = settings.updateNotifications({ defaultNotificationLevel: "mentions" });
    await started.promise;
    await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });

    if (newerMethod === "GET") await settings.load();
    expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
      true,
    );
    gate.release();
    const answered = await older;
    expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
      true,
    );
    expect(roomMuted(answered.notifications, roomId, Date.now())).toBe(true);
    expect(roomMuted((await settings.load()).notifications, roomId, Date.now())).toBe(true);
  },
);

it("keeps newer settings GET results when an earlier GET arrives last", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  const started = held<void>();
  const gate = held<void>();
  let delay = true;
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/settings") && delay) {
      delay = false;
      started.release();
      await gate.promise;
    }

    return response;
  };

  const older = settings.load();
  await started.promise;

  const changed = await fetch("/api/v1/settings/notifications", {
    method: "PATCH",
    headers: {
      "content-type": "application/json",
      "x-csrf-token": network.server.csrfToken(),
    },
    body: JSON.stringify({ roomMute: { roomId, duration: "forever" } }),
  });

  expect(changed.status).toBe(200);
  await settings.load();
  gate.release();
  const answered = await older;
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );
  expect(roomMuted(answered.notifications, roomId, Date.now())).toBe(true);
});

it.each(["policy", "badge"])(
  "keeps a newer %s refresh over a delayed mute count at an older server revision",
  async (newerKind) => {
    const started = held<void>();
    const gate = held<void>();
    const released = held<void>();
    let countRequests = 0;
    intercept = async (input, init) => {
      if (String(input).endsWith("/activity/unread_count")) {
        countRequests += 1;

        const first = countRequests === 1;

        const response = Response.json({
          unreadCount: first ? 0 : 1,
          unreadRevision: first ? 8 : 9,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });

        if (first) {
          started.release();
          await gate.promise;
          released.release();
        }

        return response;
      }

      return fetch(input, init);
    };

    mutations.setActivityUnreadCount({
      unreadCount: 1,
      unreadRevision: 7,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    });
    const stop = followNotificationPreferences();

    try {
      const roomId = SEED_IDS.rooms.general;
      await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });
      await started.promise;
      await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
      await vi.waitFor(() => expect(countRequests).toBe(2));
      await vi.waitFor(() => expect(store.getState().activity.serverUnread?.unreadCount).toBe(1));

      if (newerKind === "badge") await runAction(activity.loadUnreadCount());
      gate.release();
      await released.promise;
      await new Promise<void>((resolve) => setTimeout(resolve, 0));
      expect(store.getState().activity.unreadCount).toBe(1);
    } finally {
      gate.release();
      stop();
    }
  },
);

it("keeps a successful room mute when an older settings GET lands", async () => {
  const started = held<void>();
  const gate = held<void>();
  intercept = async (input, init) => {
    const response = await fetch(input, init);

    if (String(input).endsWith("/settings") && (init?.method ?? "GET") === "GET") {
      started.release();
      await gate.promise;
    }

    return response;
  };

  const older = settings.load();
  await started.promise;
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );
  gate.release();
  await older;
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );
});

it("accepts settings reads started after the successful write", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "forever" } });

  const changed = await fetch("/api/v1/settings/notifications", {
    method: "PATCH",
    headers: {
      "content-type": "application/json",
      "x-csrf-token": network.server.csrfToken(),
    },
    body: JSON.stringify({ roomMute: { roomId, duration: "off" } }),
  });

  expect(changed.status).toBe(200);
  await settings.load();
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    false,
  );
});

it.each(["pending", "failed"])(
  "applies an earlier successful PATCH while a newer settings request is %s",
  async (newerOutcome) => {
    const roomId = SEED_IDS.rooms.general;
    await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
    const started = held<void>();
    const olderGate = held<void>();
    const newerStarted = held<void>();
    const newerGate = held<void>();
    intercept = async (input, init) => {
      const response = await fetch(input, init);

      if (String(input).endsWith("/settings/notifications")) {
        started.release();
        await olderGate.promise;
      } else if (String(input).endsWith("/settings")) {
        newerStarted.release();
        await newerGate.promise;

        if (newerOutcome === "failed") throw new TypeError("network unavailable");
      }

      return response;
    };

    const older = settings.updateNotifications({ roomMute: { roomId, duration: "forever" } });
    await started.promise;
    const newer = settings.load();
    await newerStarted.promise;

    if (newerOutcome === "failed") {
      const rejected = expect(newer).rejects.toThrow();
      newerGate.release();
      await rejected;
    }

    olderGate.release();
    await older;
    expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
      true,
    );

    if (newerOutcome === "pending") {
      newerGate.release();
      await newer;
    }
  },
);

it("persists personal category mutes, unmutes without touching room mutes, and schedules expiry", async () => {
  const categoryId = SEED_IDS.categories.team;
  const roomId = SEED_IDS.rooms.announcements;

  await settings.updateNotifications({ roomMute: { roomId, duration: "forever" } });
  await settings.updateNotifications({
    roomCategoryMute: { categoryId, duration: "minutes15" },
  });

  expect(
    roomCategoryMuted(store.getState().sidebar.notificationPreferences, categoryId, Date.now()),
  ).toBe(true);
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );

  await settings.updateNotifications({ roomCategoryMute: { categoryId, duration: "off" } });
  expect(
    roomCategoryMuted(store.getState().sidebar.notificationPreferences, categoryId, Date.now()),
  ).toBe(false);
  expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, Date.now())).toBe(
    true,
  );
});

it("reads the sidebar again only when a settings reread changes the preferences", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  mutations.reset();
  mutations.setSidebarLoading();
  mutations.loadSidebar(await runAction(sidebar()), sidebarRowClock());
  mutations.setMe(await runAction(me()));

  const reads: string[] = [];
  intercept = async (input, init) => {
    const path = new URL(String(input), "http://campfire.test").pathname;

    if (path.endsWith("/sidebar") || path.endsWith("/activity/unread_count")) reads.push(path);

    return fetch(input, init);
  };

  const stop = followNotificationPreferences();

  try {
    // The boot's first settings read: the boot's sidebar already counted these preferences.
    await vi.waitFor(() => expect(store.getState().sidebar.notificationPreferences).toBeDefined());
    const first = store.getState().sidebar.notificationPreferences;

    // A tab focus rereads unchanged settings: the held preferences stay the same object.
    document.dispatchEvent(new Event("visibilitychange"));
    await settings.load();
    emitResync(["user"]);
    await settings.load();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(store.getState().sidebar.notificationPreferences).toBe(first);
    expect(reads).toEqual([]);

    if (first === undefined) throw new Error("Missing preferences");
    mutations.setNotificationPreferences(
      {
        ...first,
        messageSound: !first.messageSound,
        messageSoundUrl: "/bell",
        messageSoundVolume: 40,
        messageChimeVolume: 15,
      },
      new Date().toISOString(),
    );
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(reads).toEqual([]);

    // A real change (a new mute deadline) reads the sidebar and the badge again.
    await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });
    await vi.waitFor(() =>
      expect(reads.toSorted()).toEqual(["/api/v1/activity/unread_count", "/api/v1/sidebar"]),
    );
  } finally {
    stop();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  }
});

it("reads the sidebar again when a mute lands before the boot's settings read", async () => {
  const categoryId = SEED_IDS.categories.team;
  await settings.updateNotifications({ roomCategoryMute: { categoryId, duration: "off" } });
  mutations.reset();
  mutations.setSidebarLoading();
  mutations.loadSidebar(await runAction(sidebar()), sidebarRowClock());
  mutations.setMe(await runAction(me()));

  const bootRead = held<void>();
  const reads: string[] = [];
  intercept = async (input, init) => {
    const path = new URL(String(input), "http://campfire.test").pathname;

    if (path.endsWith("/sidebar") || path.endsWith("/activity/unread_count")) reads.push(path);

    if (path.endsWith("/settings") && (init?.method ?? "GET") === "GET") {
      await bootRead.promise;
    }

    return fetch(input, init);
  };

  const stop = followNotificationPreferences();

  try {
    // The mute is the first preferences the page sees: the boot's sidebar counted none of it.
    await settings.updateNotifications({ roomCategoryMute: { categoryId, duration: "forever" } });
    await vi.waitFor(() =>
      expect(reads.toSorted()).toEqual(["/api/v1/activity/unread_count", "/api/v1/sidebar"]),
    );
  } finally {
    bootRead.release();
    stop();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    await settings.updateNotifications({ roomCategoryMute: { categoryId, duration: "off" } });
  }
});

it("ends a timed mute on time when a new server time sample moves its deadline closer", async () => {
  const roomId = SEED_IDS.rooms.general;
  await settings.updateNotifications({ roomMute: { roomId, duration: "minutes15" } });
  const stop = followNotificationPreferences();

  try {
    const preferences = store.getState().sidebar.notificationPreferences;

    if (preferences === undefined) throw new Error("the mute left no preferences");

    const until = Date.parse(preferences.roomMuteUntil[String(roomId)] ?? "");
    expect(Number.isNaN(until)).toBe(false);

    // The same preferences, read when the server says the mute ends 150ms from now.
    mutations.setNotificationPreferences({ ...preferences }, new Date(until - 150).toISOString());
    expect(store.getState().sidebar.notificationPreferences).toBe(preferences);

    await new Promise<void>((resolve) => setTimeout(resolve, 320));
    const clock = store.getState().sidebar.notificationClock ?? 0;
    expect(clock).toBeGreaterThanOrEqual(until);
    expect(roomMuted(store.getState().sidebar.notificationPreferences, roomId, clock)).toBe(false);
  } finally {
    stop();
    await settings.updateNotifications({ roomMute: { roomId, duration: "off" } });
  }
});

function soundLibrary(revision: number, evaluatedAt: string) {
  return {
    revision,
    evaluatedAt,
    capacity: 20,
    selectedId: 1,
    sounds: [
      { id: 1, name: "Bell", audioUrl: "/bell", volume: 85, createdAt: evaluatedAt },
      { id: 2, name: "Horn", audioUrl: "/horn", volume: 20, createdAt: evaluatedAt },
    ],
  };
}

it.each([
  { order: "a later evaluation", ahead: 0, firstLoad: false },
  { order: "a higher revision", ahead: 1, firstLoad: false },
  { order: "a later evaluation before the first settings load", ahead: 0, firstLoad: true },
])("applies full settings while keeping playback from $order", async ({ ahead, firstLoad }) => {
  mutations.setMe(await runAction(me()));
  const initial = await runAction(loadSettings());

  if (!firstLoad) applySettingsSnapshot(initial);

  const revision = initial.revision + 1;
  const library = soundLibrary(revision + ahead, "2099-01-01T00:00:00.000000002Z");
  intercept = async () => new Response(JSON.stringify(library));
  await settings.selectNotificationSound(1);

  if (firstLoad) expect(store.getState().sidebar.notificationPreferences).toBeUndefined();

  const theme = initial.appearance.theme === "light" ? "dark" : "light";
  const evaluatedAt = "2099-01-01T00:00:00.000000001Z";
  const policy = { messageSound: false, dndEnabled: true, messageChimeVolume: 25 };

  const result = applySettingsSnapshot({
    ...initial,
    revision,
    evaluatedAt,
    appearance: { ...initial.appearance, theme },
    notifications: {
      ...initial.notifications,
      ...policy,
      messageSoundUrl: null,
      messageSoundVolume: 100,
    },
  });

  const notifications = { ...policy, messageSoundUrl: "/bell", messageSoundVolume: 85 };
  expect(result).toMatchObject({ revision, evaluatedAt, appearance: { theme }, notifications });
  expect(store.getState().sidebar.notificationPreferences).toMatchObject(notifications);
  expect(store.getState().me?.preferences).toMatchObject({ settingsRevision: revision, theme });
  expect(appearanceSnapshot().accountTheme).toBe(theme);
});

it("keeps a newer settings.updated mute when an unselected volume reply arrives late", async () => {
  const initial = await settings.load();
  const library = soundLibrary(initial.revision + 1, initial.evaluatedAt);
  const started = held<void>();
  const gate = held<void>();

  intercept = async () => {
    started.release();
    await gate.promise;

    return new Response(JSON.stringify(library));
  };

  const edit = settings.setNotificationSoundVolume(2, 20);
  await started.promise;
  applySettingsSnapshot({
    ...initial,
    revision: library.revision + 1,
    evaluatedAt: "2099-01-01T00:00:00.000000002Z",
    notifications: { ...initial.notifications, messageSoundUrl: "/bell", messageSoundVolume: 0 },
  });
  gate.release();
  await edit;
  expect(store.getState().sidebar.notificationPreferences?.messageSoundVolume).toBe(0);
});

it("accepts playback from a newer settings read started before the selection", async () => {
  const initial = await settings.load();
  const library = soundLibrary(initial.revision + 1, initial.evaluatedAt);
  const started = held<void>();
  const gate = held<void>();

  const newer = {
    ...initial,
    revision: library.revision + 1,
    notifications: { ...initial.notifications, messageSoundUrl: "/horn", messageSoundVolume: 0 },
  };

  intercept = async (input) => {
    if (String(input).endsWith("/settings")) {
      started.release();
      await gate.promise;

      return new Response(JSON.stringify(newer));
    }

    return new Response(JSON.stringify(library));
  };

  const read = settings.load();
  await started.promise;
  await settings.selectNotificationSound(1);
  gate.release();
  await read;
  expect(store.getState().sidebar.notificationPreferences).toMatchObject({
    messageSoundUrl: "/horn",
    messageSoundVolume: 0,
  });
});

it("rejects an older revision but accepts a later evaluation of the library revision", async () => {
  const initial = await settings.load();
  const library = soundLibrary(initial.revision + 1, initial.evaluatedAt);
  intercept = async () => new Response(JSON.stringify(library));
  await settings.selectNotificationSound(1);
  const cached = applySettingsSnapshot({ ...initial, revision: initial.revision - 1 });
  expect(cached).toMatchObject({
    revision: initial.revision,
    evaluatedAt: initial.evaluatedAt,
    notifications: { messageSoundUrl: "/bell", messageSoundVolume: 85 },
  });
  expect(store.getState().sidebar.notificationPreferences?.messageSoundVolume).toBe(85);

  const sameRevision = {
    ...initial,
    revision: library.revision,
    evaluatedAt: "2099-01-01T00:00:00.000000000Z",
    notifications: { ...initial.notifications, messageSoundUrl: "/bell", messageSoundVolume: 65 },
  };

  expect(applySettingsSnapshot(sameRevision)).toBe(sameRevision);
  expect(store.getState().sidebar.notificationPreferences?.messageSoundVolume).toBe(65);
});

it("keeps the new epoch's pending deletion when an earlier deletion settles", async () => {
  const started = held<void>();
  const first = held<void>();
  const second = held<void>();
  let calls = 0;

  intercept = async () => {
    calls += 1;
    started.release();
    await (calls === 1 ? first.promise : second.promise);

    return new Response(JSON.stringify(soundLibrary(1, "2026-12-15T00:00:00.000000000Z")));
  };

  const old = settings.removeNotificationSound(2);
  const rejected = expect(old).rejects.toThrow("Settings changed");
  await started.promise;
  beginSettingsEpoch();
  const current = settings.removeNotificationSound(2);

  try {
    expect(current).not.toBe(old);
    first.release();
    await rejected;
    expect(settings.removeNotificationSound(2)).toBe(current);
    expect(await settings.setNotificationSoundVolume(2, 20)).toBeNull();
  } finally {
    first.release();
    second.release();
    await current;
  }

  expect(calls).toBe(2);
});

it("never creates a sound for a different viewer after an upload", async () => {
  const initial = await settings.load();
  const upload = held<string>();
  const post = vi.fn(fetch);
  intercept = post;

  const create = settings.uploadNotificationSound(
    new File([""], "Bell.wav"),
    "Bell",
    () => upload.promise,
  );

  applySettingsSnapshot({
    ...initial,
    profile: { ...initial.profile, userId: initial.profile.userId + 1 },
  });
  upload.release("previous-viewer");
  await expect(create).rejects.toThrow("Settings changed");
  expect(post).not.toHaveBeenCalled();
});
