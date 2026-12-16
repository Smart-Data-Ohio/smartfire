import type { NotificationSoundLibrary } from "../gen/NotificationSoundLibrary.ts";
import type { Settings } from "../gen/Settings.ts";
import { applyAccountAppearance } from "../lib/appearance.ts";
import { compareSnapshots, type SnapshotVersion } from "../store/snapshot-order.ts";
import { mutations, store } from "../store/store.ts";

let latestSettings: Settings | null = null;

let latestVersion: SnapshotVersion | null = null;

let epoch = 0;

export function settingsEpoch(): number {
  return epoch;
}

/** A server restart can restore older revisions; responses already in flight belong to its predecessor. */
export function beginSettingsEpoch(): void {
  epoch += 1;
  latestSettings = null;
  latestVersion = null;
  store.setState((state) => ({
    me:
      state.me === null
        ? null
        : {
            ...state.me,
            preferences: { ...state.me.preferences, settingsRevision: 0 },
          },
  }));
}

/** Settings pages and membership writes share the same server revision ordering. */
export function applySettingsSnapshot(next: Settings): Settings {
  if (
    (latestSettings !== null && latestSettings.profile.userId !== next.profile.userId) ||
    latestVersion === null ||
    compareSnapshots(next, latestVersion) >= 0
  ) {
    latestVersion = next;
    latestSettings = next;
    const held = store.getState().me;

    if (
      held?.user.id === next.profile.userId &&
      next.revision >= held.preferences.settingsRevision
    ) {
      mutations.setMe({
        ...held,
        presenceSetting: next.status.presenceSetting,
        preferences: {
          ...held.preferences,
          settingsRevision: next.revision,
          theme: next.appearance.theme,
          textSize: next.appearance.textSize,
          appearancePreferences: next.appearance.appearancePreferences,
        },
      });
      applyAccountAppearance(next.appearance);
    }

    mutations.setNotificationPreferences(next.notifications, next.evaluatedAt);
  }

  return latestSettings ?? next;
}

export function settingsViewer(): number | undefined {
  return store.getState().me?.user.id ?? latestSettings?.profile.userId;
}

export function applyNotificationSoundLibraryPlayback(library: NotificationSoundLibrary): boolean {
  if (latestVersion !== null && compareSnapshots(library, latestVersion) < 0) return false;

  latestVersion = { revision: library.revision, evaluatedAt: library.evaluatedAt };
  const selected = library.sounds.find((sound) => sound.id === library.selectedId);
  mutations.setMessageSoundPlayback(selected?.audioUrl ?? null, selected?.volume ?? 100);

  return true;
}
